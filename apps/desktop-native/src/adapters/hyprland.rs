//! Hyprland focus adapter: IPC socket transport, socket discovery, and
//! process inspection.
//!
//! The pure reply parser and the skip policy live in `daemon::focus`. This
//! module implements the [`FocusSource`] port so the capture pipeline never
//! touches a compositor socket or `/proc` directly.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use std::{
    collections::HashSet,
    io::{Read, Write},
    os::unix::{fs::FileTypeExt, net::UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tracing::{debug, warn};

use crate::daemon::config::Config;
use crate::daemon::focus::{
    FocusInfo, SkipDecision, SkipPhase, SkipPolicy, WindowContext, parse_active_window,
};
use crate::daemon::ports::{
    Clock, FocusConfig, FocusQuery, FocusTriggers, TriggerStream, WindowContextSource,
};

const SOCKET_TIMEOUT: Duration = Duration::from_millis(800);

/// The environment values the socket resolver needs. The composition root
/// captures these once; tests build their own snapshot instead of mutating
/// the process environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SocketEnv {
    pub xdg_runtime_dir: Option<String>,
    pub instance_signature: Option<String>,
    pub socket_override: Option<String>,
}

impl SocketEnv {
    /// Capture the Hyprland-relevant environment values.
    pub fn from_process() -> Self {
        Self {
            xdg_runtime_dir: std::env::var("XDG_RUNTIME_DIR").ok(),
            instance_signature: std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok(),
            socket_override: std::env::var("HYPRRECAL_HYPR_SOCKET").ok(),
        }
    }
}

/// Hyprland focus source: resolves a live IPC socket per query, reads the
/// active window, enriches it with process metadata, and applies the skip
/// policy.
pub struct FocusInference {
    /// Instance from config. It may be stale after a compositor restart, so
    /// sockets are resolved at query time instead of being pinned here. A
    /// reload updates it through `&self`, hence the lock.
    instance: Mutex<String>,
    /// Explicit socket override (used by tests and advanced setups). When
    /// None, candidates come from the captured environment and live socket
    /// discovery.
    socket_override: Option<PathBuf>,
    /// Hyprland environment snapshot; refreshed by `set_socket_env`.
    socket_env: SocketEnv,
    /// Config-derived skip policy behind a lock so a reload can swap it
    /// through the `&self` port method.
    policy: Mutex<SkipPolicy>,
    clock: Arc<dyn Clock>,
    /// Whether smart capture wants a Hyprland event trigger stream.
    smart_capture: AtomicBool,
}

impl FocusInference {
    pub fn new(cfg: &Config, clock: Arc<dyn Clock>) -> Result<Self> {
        let inference = Self {
            instance: Mutex::new(String::new()),
            socket_override: None,
            socket_env: SocketEnv::from_process(),
            policy: Mutex::new(SkipPolicy::default()),
            clock,
            smart_capture: AtomicBool::new(false),
        };
        inference.reload_from(cfg)?;
        Ok(inference)
    }

    /// Rebuild every config-derived field from `cfg` in one pass.
    fn reload_from(&self, cfg: &Config) -> Result<()> {
        // Compile before locking so an invalid config leaves the old policy.
        let policy = SkipPolicy::from_config(cfg)?;
        *self
            .instance
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = cfg.daemon.instance.clone();
        *self
            .policy
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = policy;
        self.smart_capture
            .store(cfg.capture.mode == "smart", Ordering::Relaxed);
        Ok(())
    }

    pub fn from_config_mut(&self, cfg: &Config) -> Result<()> {
        self.reload_from(cfg)
    }

    /// Replace the socket-resolution environment snapshot (tests).
    pub fn set_socket_env(&mut self, env: SocketEnv) {
        self.socket_env = env;
    }

    /// Ask Hyprland for the active window. Returns None only when Hyprland
    /// reports no focused window. Socket failures are propagated so callers
    /// can fail closed instead of evaluating skip rules against empty data.
    pub fn current(&self) -> Result<Option<FocusInfo>> {
        let raw = self.query("activewindow")?;
        self.finish_current(raw)
    }

    /// Async form for the capture loop: the whole blocking exchange (socket
    /// discovery and the Unix-socket round trip) runs on the blocking pool so
    /// it never stalls a reactor thread.
    async fn current_offloaded(&self) -> Result<Option<FocusInfo>> {
        let env = self.socket_env.clone();
        let instance = self
            .instance
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let socket_override = self.socket_override.clone();
        let raw = tokio::task::spawn_blocking(move || {
            let candidates = match socket_override {
                Some(path) => vec![path],
                None => socket::candidates(&env, &instance)?,
            };
            query_candidates(&candidates, "activewindow")
        })
        .await
        .context("focus query task failed")??;
        self.finish_current(raw)
    }

    fn finish_current(&self, raw: String) -> Result<Option<FocusInfo>> {
        if raw.trim().is_empty() || raw.starts_with("Invalid") {
            return Ok(None);
        }
        let mut info = parse_active_window(&raw)?;
        info.timestamp = self.clock.now_iso();
        Ok(Some(info))
    }

    /// Ordered socket candidates for this focus query. Resolving on every call
    /// lets the daemon follow a compositor restart without a config reload.
    fn socket_candidates(&self) -> Result<Vec<PathBuf>> {
        match &self.socket_override {
            Some(path) => Ok(vec![path.clone()]),
            None => {
                let instance = self
                    .instance
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .clone();
                socket::candidates(&self.socket_env, &instance)
            }
        }
    }

    fn query(&self, command: &str) -> Result<String> {
        let candidates = self.socket_candidates()?;
        query_candidates(&candidates, command)
    }

    /// Wake-up stream for smart capture. Resolves the event socket from the
    /// current environment snapshot and spawns the listener.
    pub fn triggers(&self) -> Option<TriggerStream> {
        if !self.smart_capture.load(Ordering::Relaxed) {
            return None;
        }
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let (tx, receiver) = tokio::sync::mpsc::channel(8);
        let env = self.socket_env.clone();
        let instance = self
            .instance
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let task = handle.spawn(crate::adapters::hypr_events::listen(env, instance, tx));
        Some(TriggerStream {
            receiver,
            task: Some(task),
        })
    }
}

#[async_trait]
#[async_trait]
impl FocusQuery for FocusInference {
    async fn current(&self) -> Result<Option<FocusInfo>> {
        self.current_offloaded().await
    }
}

impl crate::daemon::ports::SkipPolicy for FocusInference {
    fn evaluate(&self, focus: &FocusInfo) -> Vec<SkipDecision> {
        let policy = self
            .policy
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        policy.evaluate_all(focus, &self.clock.now_iso())
    }

    fn evaluate_phase(&self, focus: &FocusInfo, phase: SkipPhase) -> SkipDecision {
        let policy = self
            .policy
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        policy.evaluate(focus, phase, &self.clock.now_iso())
    }
}

impl WindowContextSource for FocusInference {
    fn window_context(&self, focus: &FocusInfo) -> WindowContext {
        window_context(focus)
    }

    fn process_name(&self, pid: i64) -> Option<String> {
        process_name(pid)
    }
}

impl FocusTriggers for FocusInference {
    fn triggers(&self) -> Option<TriggerStream> {
        FocusInference::triggers(self)
    }
}

impl FocusConfig for FocusInference {
    fn reload_config(&self, cfg: &Config) -> Result<()> {
        self.from_config_mut(cfg)
    }
}

fn query_candidates(candidates: &[PathBuf], command: &str) -> Result<String> {
    let mut last_error = None;
    for socket in candidates {
        match query_socket(socket, command) {
            Ok(response) => return Ok(response),
            Err(e) => {
                debug!(error = %e, socket = %socket.display(), "focus query failed on socket candidate");
                last_error = Some(e);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no Hyprland socket candidates")))
}

fn query_socket(socket: &Path, command: &str) -> Result<String> {
    let mut stream = UnixStream::connect(socket).with_context(|| {
        format!(
            "connecting to Hyprland socket {} (is Hyprland running?)",
            socket.display()
        )
    })?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    stream.write_all(command.as_bytes())?;
    stream.flush()?;
    let mut buf = Vec::with_capacity(4096);
    stream.read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Hyprland socket resolution over an injected environment snapshot.
pub mod socket {
    use super::*;

    fn runtime_dir(env: &SocketEnv) -> PathBuf {
        match &env.xdg_runtime_dir {
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })),
        }
    }

    fn socket_path_in(runtime: &Path, instance: &str) -> PathBuf {
        runtime.join("hypr").join(instance).join(".socket.sock")
    }

    pub fn is_live_socket(path: &Path) -> bool {
        std::fs::metadata(path)
            .map(|m| m.file_type().is_socket())
            .unwrap_or(false)
    }

    /// Path for a single instance, without checking whether it is still alive.
    pub fn path(env: &SocketEnv, instance: &str) -> Result<PathBuf> {
        if let Some(path) = &env.socket_override {
            return Ok(PathBuf::from(path));
        }
        let instance = if instance.is_empty() {
            env.instance_signature
                .clone()
                .filter(|sig| !sig.is_empty())
                .ok_or_else(|| anyhow::anyhow!("no HYPRLAND_INSTANCE_SIGNATURE"))?
        } else {
            instance.to_string()
        };
        Ok(socket_path_in(&runtime_dir(env), &instance))
    }

    /// Resolve live Hyprland command sockets in priority order: explicit
    /// override, live environment signature, configured instance, then
    /// discovered sockets. A stale config signature can no longer pin focus to
    /// a compositor that is gone. Fail closed with an actionable error when
    /// nothing is listening.
    pub fn candidates(env: &SocketEnv, instance: &str) -> Result<Vec<PathBuf>> {
        if let Some(path) = &env.socket_override {
            return Ok(vec![PathBuf::from(path)]);
        }

        let runtime = runtime_dir(env);
        let root = runtime.join("hypr");
        let mut signatures = Vec::new();
        if let Some(sig) = &env.instance_signature
            && !sig.is_empty()
        {
            signatures.push(sig.clone());
        }
        if !instance.is_empty() {
            signatures.push(instance.to_string());
        }

        // Discovery is a fallback for restarts that changed the signature
        // after the daemon (and its environment) started. Order is
        // deterministic so retries are reproducible.
        let mut discovered = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                // `root` already contains the `hypr` component.
                if is_live_socket(&root.join(&name).join(".socket.sock")) {
                    discovered.push(name);
                }
            }
        }
        discovered.sort();
        signatures.extend(discovered);

        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for sig in signatures {
            if !seen.insert(sig.clone()) {
                continue;
            }
            let path = root.join(&sig).join(".socket.sock");
            if is_live_socket(&path) {
                candidates.push(path);
            }
        }
        if candidates.is_empty() {
            bail!(
                "no live Hyprland IPC socket found under {} (is Hyprland running? set HYPRRECAL_HYPR_SOCKET to override)",
                root.display()
            );
        }
        if candidates.len() > 1 {
            warn!(
                count = candidates.len(),
                "multiple live Hyprland sockets; trying candidates in order"
            );
        }
        Ok(candidates)
    }
}

/// Best-effort process name from /proc for extra inference signal.
pub fn process_name(pid: i64) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let comm = comm.trim();
    (!comm.is_empty()).then(|| comm.to_string())
}

/// Extra context for the focused window. This is best-effort metadata and
/// never reads command-line arguments, which can contain secrets.
pub fn window_context(focus: &FocusInfo) -> WindowContext {
    let classes = format!("{} {}", focus.class, focus.initial_class).to_ascii_lowercase();
    let browser = is_browser_class(&classes);
    let terminal = is_terminal_class(&classes);
    let mut context = WindowContext {
        process: process_name(focus.pid),
        browser_tab: browser
            .then(|| browser_tab_from_title(&focus.title))
            .flatten(),
        ..Default::default()
    };
    if terminal && let Some((child, cwd)) = terminal_child_context(focus.pid) {
        context.terminal_child = Some(child);
        context.terminal_cwd = cwd;
    }
    context
}

fn is_browser_class(classes: &str) -> bool {
    [
        "firefox",
        "chromium",
        "chrome",
        "brave",
        "vivaldi",
        "opera",
        "librewolf",
        "floorp",
        "qutebrowser",
        "epiphany",
        "falkon",
    ]
    .iter()
    .any(|token| classes.contains(token))
}

fn is_terminal_class(classes: &str) -> bool {
    [
        "kitty",
        "alacritty",
        "foot",
        "wezterm",
        "ghostty",
        "konsole",
        "xterm",
        "terminator",
        "tilix",
        "urxvt",
        "terminal",
    ]
    .iter()
    .any(|token| classes.contains(token))
}

/// Extract the active tab title from a browser window title. Browsers put the
/// page title first, followed by a separator and the browser name.
fn browser_tab_from_title(title: &str) -> Option<String> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    for separator in [" — ", " - ", " | "] {
        if let Some((tab, _)) = title.split_once(separator) {
            let tab = tab.trim();
            if !tab.is_empty() {
                return Some(tab.to_string());
            }
        }
    }
    Some(title.to_string())
}

fn terminal_child_context(pid: i64) -> Option<(String, Option<String>)> {
    if pid <= 0 {
        return None;
    }
    let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).ok()?;
    let child = children.split_whitespace().next()?;
    let child_pid: i64 = child.parse().ok()?;
    let comm = std::fs::read_to_string(format!("/proc/{child_pid}/comm"))
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())?;
    let cwd = std::fs::read_link(format!("/proc/{child_pid}/cwd"))
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
        .filter(|path| !path.is_empty());
    Some((comm, cwd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::runtime::FixedClock;
    use std::os::unix::net::UnixListener;

    fn make_socket(root: &Path, signature: &str) -> PathBuf {
        let dir = root.join("hypr").join(signature);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".socket.sock");
        // Keep the listener alive: dropping it removes the socket file.
        let listener = UnixListener::bind(&path).unwrap();
        std::mem::forget(listener);
        path
    }

    #[test]
    fn no_live_socket_fails_closed_with_actionable_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let env = SocketEnv {
            xdg_runtime_dir: Some(dir.path().display().to_string()),
            ..Default::default()
        };
        let error = socket::candidates(&env, "stale-signature")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("no live Hyprland IPC socket found"),
            "{error}"
        );
    }

    #[test]
    fn stale_config_instance_falls_back_to_discovered_socket() {
        let dir = tempfile::TempDir::new().unwrap();
        let env = SocketEnv {
            xdg_runtime_dir: Some(dir.path().display().to_string()),
            ..Default::default()
        };
        let live = make_socket(dir.path(), "live-signature");
        let candidates = socket::candidates(&env, "stale-signature").unwrap();
        assert_eq!(candidates, vec![live]);
    }

    #[test]
    fn live_environment_signature_wins_over_stale_config() {
        let dir = tempfile::TempDir::new().unwrap();
        let env = SocketEnv {
            xdg_runtime_dir: Some(dir.path().display().to_string()),
            instance_signature: Some("env-signature".to_string()),
            socket_override: None,
        };
        let live = make_socket(dir.path(), "env-signature");
        let stale = make_socket(dir.path(), "config-signature");
        let candidates = socket::candidates(&env, "config-signature").unwrap();
        assert_eq!(candidates.first(), Some(&live));
        assert!(candidates.contains(&stale));
    }

    #[test]
    fn focus_follows_the_configured_instance_after_reload() {
        let dir = tempfile::TempDir::new().unwrap();
        let preferred = make_socket(dir.path(), "zzz-preferred");
        let other = make_socket(dir.path(), "aaa-other");
        let mut cfg = Config::default();
        cfg.daemon.instance = "zzz-preferred".to_string();
        let mut inference = FocusInference::new(&cfg, Arc::new(FixedClock(0))).unwrap();
        inference.set_socket_env(SocketEnv {
            xdg_runtime_dir: Some(dir.path().display().to_string()),
            ..Default::default()
        });
        // The configured instance outranks alphabetically earlier discovery.
        assert_eq!(
            inference.socket_candidates().unwrap().first(),
            Some(&preferred)
        );

        cfg.daemon.instance = "aaa-other".to_string();
        inference.from_config_mut(&cfg).unwrap();
        assert_eq!(inference.socket_candidates().unwrap().first(), Some(&other));
    }

    #[test]
    fn explicit_socket_override_is_used_verbatim() {
        let custom = PathBuf::from("/tmp/hyprrecal-explicit.sock");
        let env = SocketEnv {
            socket_override: Some(custom.display().to_string()),
            ..Default::default()
        };
        assert_eq!(
            socket::candidates(&env, "any-instance").unwrap(),
            vec![custom]
        );
    }

    #[test]
    fn socket_path_requires_instance_and_uses_explicit_instance() {
        let dir = tempfile::TempDir::new().unwrap();
        let env = SocketEnv {
            xdg_runtime_dir: Some(dir.path().display().to_string()),
            ..Default::default()
        };

        let empty = socket::path(&env, "");
        let explicit = socket::path(&env, "instance-abc");

        // No signature means no usable socket path, not a bogus path.
        assert!(empty.is_err());
        assert_eq!(
            explicit.unwrap(),
            dir.path()
                .join("hypr")
                .join("instance-abc")
                .join(".socket.sock")
        );
    }

    #[test]
    fn missing_socket_override_is_reported_as_unavailable() {
        let clock = Arc::new(FixedClock(0));
        let mut inference = FocusInference::new(&Config::default(), clock).unwrap();
        inference.socket_override = Some(PathBuf::from("/nonexistent/hyprrecal-test/.socket.sock"));
        // Propagate the error so the capture pipeline can fail closed.
        assert!(inference.current().is_err());
    }

    #[test]
    fn smart_capture_subscribes_to_hyprland_events_only() {
        let clock = Arc::new(FixedClock(0));
        let cfg = Config::default();
        let mut inference = FocusInference::new(&cfg, clock).unwrap();
        // Never touch a real compositor from a unit test.
        inference.socket_override = Some(PathBuf::from("/nonexistent/hyprrecal-test/.socket.sock"));
        assert!(inference.triggers().is_none());

        let mut cfg = cfg;
        cfg.capture.mode = "smart".to_string();
        inference.from_config_mut(&cfg).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let stream = runtime.block_on(async { inference.triggers() });
        assert!(stream.is_some());
        if let Some(stream) = stream
            && let Some(task) = stream.task
        {
            task.abort();
        }
    }
}
