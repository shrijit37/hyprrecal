//! Hyprland focused-window inference and skip-list evaluation.
//!
//! Socket resolution (an adapter concern) lives in [`socket`], driven by an
//! injectable [`SocketEnv`] snapshot instead of direct environment reads.
//! The skip policy (`evaluate`, `evaluate_phase`) is pure: no I/O, no clock,
//! only the injected timestamp. Results are typed and carry timestamps for
//! time-backed records.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    os::unix::{fs::FileTypeExt, net::UnixStream},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tracing::{debug, warn};

use crate::daemon::config::{CompiledRule, Config};
use crate::daemon::ports::{Clock, FocusSource};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FocusInfo {
    pub timestamp: String,
    pub address: String,
    pub mapped: bool,
    pub hidden: bool,
    pub visible: bool,
    pub class: String,
    pub title: String,
    pub initial_class: String,
    pub initial_title: String,
    pub workspace_id: i64,
    pub workspace_name: String,
    pub monitor: i64,
    pub pid: i64,
    pub xwayland: bool,
    pub fullscreen: bool,
    pub floating: bool,
    pub inhibited_idle: bool,
    /// Focused window geometry from Hyprland (`at` and `size`).
    pub at_x: i64,
    pub at_y: i64,
    pub width: i64,
    pub height: i64,
}

impl FocusInfo {
    pub fn app_key(&self) -> String {
        let c = if self.class.is_empty() {
            &self.initial_class
        } else {
            &self.class
        };
        c.split('.').next_back().unwrap_or(c).to_ascii_lowercase()
    }

    /// Bounds of the focused window when Hyprland reported usable geometry.
    pub fn capture_region(&self) -> Option<crate::daemon::capture::CaptureRegion> {
        if self.width <= 0 || self.height <= 0 {
            return None;
        }
        Some(crate::daemon::capture::CaptureRegion {
            x: self.at_x,
            y: self.at_y,
            height: self.height,
            width: self.width,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowContext {
    pub process: Option<String>,
    pub browser_tab: Option<String>,
    pub terminal_child: Option<String>,
    pub terminal_cwd: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipPhase {
    Capture,
    Ocr,
    Embedding,
    Llm,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkipDecision {
    pub skipped: bool,
    pub reason: String,
    pub rule_id: String,
    pub phase: SkipPhase,
    pub evaluated_at: String,
}

impl SkipDecision {
    fn allow(phase: SkipPhase, evaluated_at: String) -> Self {
        Self {
            skipped: false,
            reason: String::new(),
            rule_id: String::new(),
            phase,
            evaluated_at,
        }
    }
}

const BUILTIN_SKIP_RULES: &[(&str, &str, SkipPhase)] = &[
    // Video players
    ("mpv", "video player", SkipPhase::Capture),
    ("vlc", "video player", SkipPhase::Capture),
    ("totem", "video player", SkipPhase::Capture),
    ("celluloid", "video player", SkipPhase::Capture),
    ("xffplay", "video player", SkipPhase::Capture),
    ("iina", "video player", SkipPhase::Capture),
    // Games and launchers
    ("steam", "game launcher", SkipPhase::Capture),
    ("lutris", "game launcher", SkipPhase::Capture),
    ("heroic", "game launcher", SkipPhase::Capture),
    ("bottles", "game launcher", SkipPhase::Capture),
    ("game", "game", SkipPhase::Capture),
    ("emulator", "emulator", SkipPhase::Capture),
    ("retroarch", "emulator", SkipPhase::Capture),
    ("dolphin", "emulator", SkipPhase::Capture),
    ("rpcs3", "emulator", SkipPhase::Capture),
    // Privacy sensitive
    ("keepass", "password manager", SkipPhase::Capture),
    ("keepassxc", "password manager", SkipPhase::Capture),
    ("bitwarden", "password manager", SkipPhase::Capture),
    ("1password", "password manager", SkipPhase::Capture),
    ("password", "password manager", SkipPhase::Capture),
    ("secret", "secret manager", SkipPhase::Capture),
    ("vault", "secret manager", SkipPhase::Capture),
];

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

pub struct FocusInference {
    /// Instance from config. It may be stale after a compositor restart, so
    /// sockets are resolved at query time instead of being pinned here. A
    /// reload updates it through `&self`, hence the lock.
    instance: std::sync::Mutex<String>,
    /// Explicit socket override (used by tests and advanced setups). When None,
    /// candidates come from the captured environment and live socket discovery.
    socket_override: Option<PathBuf>,
    /// Hyprland environment snapshot; refreshed by `set_socket_env`.
    socket_env: SocketEnv,
    /// Config-derived skip policy behind a lock so a reload can swap it
    /// through the `&self` port method.
    policy: std::sync::Mutex<SkipPolicy>,
    clock: Arc<dyn Clock>,
}

/// The config-derived half of focus inference: compiled skip rules plus the
/// builtin and fullscreen switches. Immutable between reloads.
#[derive(Default)]
pub struct SkipPolicy {
    rules: Vec<CompiledRule>,
    skip_fullscreen: bool,
    use_builtin: bool,
    title_patterns: Vec<regex::Regex>,
    class_patterns: Vec<regex::Regex>,
}

impl FocusInference {
    pub fn new(cfg: &Config, clock: Arc<dyn Clock>) -> Result<Self> {
        let inference = Self {
            instance: std::sync::Mutex::new(String::new()),
            socket_override: None,
            socket_env: SocketEnv::from_process(),
            policy: std::sync::Mutex::new(SkipPolicy::default()),
            clock,
        };
        inference.reload_from(cfg)?;
        Ok(inference)
    }

    /// Rebuild every config-derived field from `cfg` in one pass.
    fn reload_from(&self, cfg: &Config) -> Result<()> {
        let compiled = cfg.compile_skip_patterns()?;
        *self
            .instance
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = cfg.daemon.instance.clone();
        let mut policy = self
            .policy
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        policy.rules = compiled.rules;
        policy.skip_fullscreen = cfg.privacy.skip_fullscreen;
        policy.use_builtin = cfg.privacy.use_builtin_skip_rules;
        policy.title_patterns = compiled.title_patterns;
        policy.class_patterns = compiled.class_patterns;
        Ok(())
    }

    pub fn from_config_mut(&self, cfg: &Config) -> Result<()> {
        self.reload_from(cfg)
    }

    /// Replace the socket-resolution environment snapshot (reload path).
    pub fn set_socket_env(&mut self, env: SocketEnv) {
        self.socket_env = env;
    }

    /// Ask Hyprland for the active window. Returns None only when Hyprland
    /// reports no focused window. Socket failures are propagated so callers can
    /// fail closed instead of evaluating skip rules against empty data.
    pub fn current(&self) -> Result<Option<FocusInfo>> {
        let raw = self.query("activewindow")?;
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
        let mut last_error = None;
        for socket in candidates {
            match query_socket(&socket, command) {
                Ok(response) => return Ok(response),
                Err(e) => {
                    debug!(error = %e, socket = %socket.display(), "focus query failed on socket candidate");
                    last_error = Some(e);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no Hyprland socket candidates")))
    }

    /// Evaluate every phase. Allow rules override skip rules.
    pub fn evaluate(&self, focus: &FocusInfo) -> Vec<SkipDecision> {
        let policy = self
            .policy
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let evaluated_at = self.clock.now_iso();
        [
            SkipPhase::Capture,
            SkipPhase::Ocr,
            SkipPhase::Embedding,
            SkipPhase::Llm,
        ]
        .into_iter()
        .map(|phase| Self::evaluate_phase_with(&policy, focus, phase, &evaluated_at))
        .collect()
    }

    pub fn evaluate_phase(&self, focus: &FocusInfo, phase: SkipPhase) -> SkipDecision {
        let policy = self
            .policy
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let evaluated_at = self.clock.now_iso();
        Self::evaluate_phase_with(&policy, focus, phase, &evaluated_at)
    }

    /// Pure decision function: identical rules for every config snapshot,
    /// timestamp injected.
    fn evaluate_phase_with(
        policy: &SkipPolicy,
        focus: &FocusInfo,
        phase: SkipPhase,
        evaluated_at: &str,
    ) -> SkipDecision {
        // Explicit allow rules first.
        for rule in &policy.rules {
            if rule.group != "allow" || !rule_matches(rule, focus) {
                continue;
            }
            let blocks = match phase {
                SkipPhase::Capture => rule.skip_capture,
                SkipPhase::Ocr => rule.skip_ocr,
                SkipPhase::Embedding => rule.skip_embedding,
                SkipPhase::Llm => rule.skip_llm,
            };
            if !blocks {
                return SkipDecision::allow(phase, evaluated_at.to_string());
            }
        }

        if policy.use_builtin
            && policy.skip_fullscreen
            && focus.fullscreen
            && phase == SkipPhase::Capture
        {
            return SkipDecision {
                skipped: true,
                reason: "fullscreen window".to_string(),
                rule_id: "builtin-fullscreen".to_string(),
                phase,
                evaluated_at: evaluated_at.to_string(),
            };
        }

        let haystack = format!(
            "{} {} {} {}",
            focus.class, focus.initial_class, focus.title, focus.initial_title
        )
        .to_ascii_lowercase();

        if policy.use_builtin {
            for (needle, reason, builtin_phase) in BUILTIN_SKIP_RULES {
                if *builtin_phase == phase && haystack.contains(needle) {
                    return SkipDecision {
                        skipped: true,
                        reason: (*reason).to_string(),
                        rule_id: format!("builtin-{needle}"),
                        phase,
                        evaluated_at: evaluated_at.to_string(),
                    };
                }
            }
        }

        for pattern in &policy.class_patterns {
            if pattern.is_match(&focus.class) || pattern.is_match(&focus.initial_class) {
                return SkipDecision {
                    skipped: true,
                    reason: format!("class pattern {}", pattern.as_str()),
                    rule_id: "class-pattern".to_string(),
                    phase,
                    evaluated_at: evaluated_at.to_string(),
                };
            }
        }
        for pattern in &policy.title_patterns {
            if pattern.is_match(&focus.title) || pattern.is_match(&focus.initial_title) {
                return SkipDecision {
                    skipped: true,
                    reason: format!("title pattern {}", pattern.as_str()),
                    rule_id: "title-pattern".to_string(),
                    phase,
                    evaluated_at: evaluated_at.to_string(),
                };
            }
        }

        for rule in &policy.rules {
            if rule.group != "extra" || !rule_matches(rule, focus) {
                continue;
            }
            let blocks = match phase {
                SkipPhase::Capture => rule.skip_capture,
                SkipPhase::Ocr => rule.skip_ocr,
                SkipPhase::Embedding => rule.skip_embedding,
                SkipPhase::Llm => rule.skip_llm,
            };
            if blocks {
                return SkipDecision {
                    skipped: true,
                    reason: if rule.reason.is_empty() {
                        format!("rule {}", rule.id)
                    } else {
                        rule.reason.clone()
                    },
                    rule_id: rule.id.clone(),
                    phase,
                    evaluated_at: evaluated_at.to_string(),
                };
            }
        }

        SkipDecision::allow(phase, evaluated_at.to_string())
    }
}

#[async_trait]
impl FocusSource for FocusInference {
    async fn current(&self) -> Result<Option<FocusInfo>> {
        // A blocking Unix-socket exchange; keep it off the reactor threads.
        FocusInference::current(self)
    }

    fn evaluate(&self, focus: &FocusInfo) -> Vec<SkipDecision> {
        FocusInference::evaluate(self, focus)
    }

    fn evaluate_phase(&self, focus: &FocusInfo, phase: SkipPhase) -> SkipDecision {
        FocusInference::evaluate_phase(self, focus, phase)
    }

    fn reload_config(&self, cfg: &Config) -> Result<()> {
        self.from_config_mut(cfg)
    }
}

fn rule_matches(rule: &CompiledRule, focus: &FocusInfo) -> bool {
    if let Some(w) = rule.workspace
        && w != focus.workspace_id
    {
        return false;
    }
    if let Some(re) = &rule.class
        && !re.is_match(&focus.class)
        && !re.is_match(&focus.initial_class)
    {
        return false;
    }
    if let Some(re) = &rule.title
        && !re.is_match(&focus.title)
        && !re.is_match(&focus.initial_title)
    {
        return false;
    }
    true
}

fn query_socket(socket: &Path, command: &str) -> Result<String> {
    let mut stream = UnixStream::connect(socket).with_context(|| {
        format!(
            "connecting to Hyprland socket {} (is Hyprland running?)",
            socket.display()
        )
    })?;
    stream.set_read_timeout(Some(Duration::from_millis(800)))?;
    stream.set_write_timeout(Some(Duration::from_millis(800)))?;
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

    fn is_live_socket(path: &Path) -> bool {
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

/// Parse Hyprland's human-readable `activewindow` reply.
/// Kept separate from IPC so it is unit-testable without Hyprland. The
/// timestamp is injected by the caller.
pub fn parse_active_window(raw: &str) -> Result<FocusInfo> {
    let mut info = FocusInfo::default();
    let mut fields: HashMap<&str, String> = HashMap::new();
    for line in raw.lines() {
        if !line.starts_with('\t') {
            if let Some(rest) = line.strip_prefix("Window ")
                && let Some((addr, _)) = rest.split_once(" -> ")
            {
                info.address = addr.to_string();
            }
            continue;
        }
        if let Some((k, v)) = line.trim().split_once(':') {
            fields.insert(k.trim(), v.trim().to_string());
        }
    }
    macro_rules! str_field {
        ($name:literal, $target:ident) => {
            if let Some(v) = fields.get($name) {
                info.$target = v.clone();
            }
        };
    }
    macro_rules! int_field {
        ($name:literal, $target:ident) => {
            if let Some(v) = fields.get($name) {
                info.$target = v.parse().unwrap_or_default();
            }
        };
    }
    macro_rules! bool_field {
        ($name:literal, $target:ident) => {
            if let Some(v) = fields.get($name) {
                info.$target = v == "1" || v.eq_ignore_ascii_case("true");
            }
        };
    }
    str_field!("class", class);
    str_field!("title", title);
    str_field!("initialClass", initial_class);
    str_field!("initialTitle", initial_title);
    int_field!("workspace", workspace_id);
    int_field!("monitor", monitor);
    int_field!("pid", pid);
    bool_field!("mapped", mapped);
    bool_field!("hidden", hidden);
    bool_field!("visible", visible);
    bool_field!("xwayland", xwayland);
    bool_field!("floating", floating);
    bool_field!("inhibitingIdle", inhibited_idle);
    if let Some(v) = fields.get("fullscreen") {
        info.fullscreen = v.parse::<i64>().unwrap_or(0) > 0;
    }
    // Geometry is optional metadata for focus inference; only a complete,
    // positive at/size pair becomes a capture region. Missing or malformed
    // geometry leaves `capture_region()` as `None` so focused-window capture
    // fails closed at the call site while focus/skip evaluation still works.
    if let (Some((x, y)), Some((w, h))) = (
        fields.get("at").and_then(|v| parse_pair(v)),
        fields.get("size").and_then(|v| parse_pair(v)),
    ) && w > 0
        && h > 0
    {
        info.at_x = x;
        info.at_y = y;
        info.width = w;
        info.height = h;
    }
    if let Some(ws) = fields.get("workspace") {
        // Format: "1 (1)" or "name (id)". Use the numeric id in parens when present.
        if let Some(open) = ws.rfind('(') {
            if let Some(close) = ws.rfind(')') {
                if let Ok(id) = ws[open + 1..close].parse::<i64>() {
                    info.workspace_id = id;
                }
                info.workspace_name = ws[..open].trim().to_string();
            }
        } else {
            info.workspace_name.clone_from(ws);
        }
    }
    Ok(info)
}

fn parse_pair(raw: &str) -> Option<(i64, i64)> {
    let (a, b) = raw.split_once(',')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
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
    fn parse_active_window_keeps_focus_data_without_usable_geometry() {
        let valid = "Window 123 -> 456:\n\taddress: 0x123\n\tclass: kitty\n\ttitle: shell\n\tat: 10,20\n\tsize: 800,600\n";
        let info = parse_active_window(valid).unwrap();
        assert_eq!(info.class, "kitty");
        assert_eq!(info.capture_region().unwrap().width, 800);

        for incomplete in [
            "Window 123 -> 456:\n\taddress: 0x123\n\tclass: kitty\n\ttitle: shell\n",
            "Window 123 -> 456:\n\tclass: kitty\n\tat: 10,20\n\tsize: 800,0\n",
            "Window 123 -> 456:\n\tclass: kitty\n\tat: malformed\n\tsize: 800,600\n",
        ] {
            let info = parse_active_window(incomplete).unwrap();
            assert_eq!(info.class, "kitty", "{incomplete}");
            assert!(info.capture_region().is_none(), "{incomplete}");
        }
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
        let mut inference =
            FocusInference::new(&crate::daemon::config::Config::default(), clock).unwrap();
        inference.socket_override = Some(PathBuf::from("/nonexistent/hyprrecal-test/.socket.sock"));
        // Propagate the error so the capture pipeline can fail closed.
        assert!(inference.current().is_err());
    }

    #[test]
    fn skip_decisions_carry_the_injected_timestamp() {
        let clock = Arc::new(FixedClock(1_500));
        let inference =
            FocusInference::new(&crate::daemon::config::Config::default(), clock).unwrap();
        let focus = FocusInfo::default();
        let decisions = inference.evaluate(&focus);
        assert!(
            decisions
                .iter()
                .all(|d| d.evaluated_at == "1970-01-01T00:00:01.500Z")
        );
    }
}
