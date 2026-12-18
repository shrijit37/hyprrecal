//! Hyprland focused-window inference and skip-list evaluation.
//!
//! Uses the Hyprland UNIX command socket (no X11, no polling of X properties).
//! Results are typed and carry timestamps for time-backed records.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::{Read, Write},
    os::unix::{fs::FileTypeExt, net::UnixStream},
    path::{Path, PathBuf},
    time::Duration,
};
use tracing::{debug, warn};

use crate::daemon::config::{CompiledRule, Config};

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
            width: self.width,
            height: self.height,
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
    fn allow(phase: SkipPhase) -> Self {
        Self {
            skipped: false,
            reason: String::new(),
            rule_id: String::new(),
            phase,
            evaluated_at: crate::daemon::config::now_iso(),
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

pub struct FocusInference {
    /// Instance from config. It may be stale after a compositor restart, so
    /// sockets are resolved at query time instead of being pinned here.
    instance: String,
    /// Explicit socket override (used by tests and advanced setups). When None,
    /// candidates come from the environment, config and live socket discovery.
    socket_override: Option<PathBuf>,
    rules: Vec<CompiledRule>,
    skip_fullscreen: bool,
    use_builtin: bool,
    title_patterns: Vec<regex::Regex>,
    class_patterns: Vec<regex::Regex>,
}

impl FocusInference {
    pub fn new(cfg: &Config) -> Result<Self> {
        let rules = cfg.compile_skip_patterns()?;
        let title_patterns = cfg
            .privacy
            .skip_title_patterns
            .iter()
            .map(|p| regex::Regex::new(p).map_err(anyhow::Error::from))
            .collect::<Result<Vec<_>>>()?;
        let class_patterns = cfg
            .privacy
            .skip_class_patterns
            .iter()
            .map(|p| regex::Regex::new(p).map_err(anyhow::Error::from))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            instance: cfg.daemon.instance.clone(),
            socket_override: None,
            rules,
            skip_fullscreen: cfg.privacy.skip_fullscreen,
            use_builtin: cfg.privacy.use_builtin_skip_rules,
            title_patterns,
            class_patterns,
        })
    }

    pub fn from_config_mut(&mut self, cfg: &Config) -> Result<()> {
        self.instance = cfg.daemon.instance.clone();
        self.rules = cfg.compile_skip_patterns()?;
        self.skip_fullscreen = cfg.privacy.skip_fullscreen;
        self.use_builtin = cfg.privacy.use_builtin_skip_rules;
        self.title_patterns = cfg
            .privacy
            .skip_title_patterns
            .iter()
            .map(|p| regex::Regex::new(p).map_err(anyhow::Error::from))
            .collect::<Result<Vec<_>>>()?;
        self.class_patterns = cfg
            .privacy
            .skip_class_patterns
            .iter()
            .map(|p| regex::Regex::new(p).map_err(anyhow::Error::from))
            .collect::<Result<Vec<_>>>()?;
        Ok(())
    }

    /// Ask Hyprland for the active window. Returns None only when Hyprland
    /// reports no focused window. Socket failures are propagated so callers can
    /// fail closed instead of evaluating skip rules against empty data.
    pub fn current(&self) -> Result<Option<FocusInfo>> {
        let raw = self.query("activewindow")?;
        if raw.trim().is_empty() || raw.starts_with("Invalid") {
            return Ok(None);
        }
        Ok(Some(parse_active_window(&raw)?))
    }

    /// Ordered socket candidates for this focus query. Resolving on every call
    /// lets the daemon follow a compositor restart without a config reload.
    fn socket_candidates(&self) -> Result<Vec<PathBuf>> {
        match &self.socket_override {
            Some(path) => Ok(vec![path.clone()]),
            None => socket_candidates(&self.instance),
        }
    }

    fn query(&self, command: &str) -> Result<String> {
        let candidates = self.socket_candidates()?;
        let mut last_error = None;
        for socket in candidates {
            match self.query_socket(&socket, command) {
                Ok(response) => return Ok(response),
                Err(e) => {
                    debug!(error = %e, socket = %socket.display(), "focus query failed on socket candidate");
                    last_error = Some(e);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no Hyprland socket candidates")))
    }

    fn query_socket(&self, socket: &Path, command: &str) -> Result<String> {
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

    /// Evaluate every phase. Allow rules override skip rules.
    pub fn evaluate(&self, focus: &FocusInfo, cfg: &Config) -> Vec<SkipDecision> {
        [
            SkipPhase::Capture,
            SkipPhase::Ocr,
            SkipPhase::Embedding,
            SkipPhase::Llm,
        ]
        .into_iter()
        .map(|phase| self.evaluate_phase(focus, cfg, phase))
        .collect()
    }

    pub fn evaluate_phase(
        &self,
        focus: &FocusInfo,
        _cfg: &Config,
        phase: SkipPhase,
    ) -> SkipDecision {
        // Explicit allow rules first.
        for rule in &self.rules {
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
                return SkipDecision::allow(phase);
            }
        }

        if self.use_builtin
            && self.skip_fullscreen
            && focus.fullscreen
            && phase == SkipPhase::Capture
        {
            return SkipDecision {
                skipped: true,
                reason: "fullscreen window".to_string(),
                rule_id: "builtin-fullscreen".to_string(),
                phase,
                evaluated_at: crate::daemon::config::now_iso(),
            };
        }

        let haystack = format!(
            "{} {} {} {}",
            focus.class, focus.initial_class, focus.title, focus.initial_title
        )
        .to_ascii_lowercase();

        if self.use_builtin {
            for (needle, reason, builtin_phase) in BUILTIN_SKIP_RULES {
                if *builtin_phase == phase && haystack.contains(needle) {
                    return SkipDecision {
                        skipped: true,
                        reason: (*reason).to_string(),
                        rule_id: format!("builtin-{needle}"),
                        phase,
                        evaluated_at: crate::daemon::config::now_iso(),
                    };
                }
            }
        }

        for pattern in &self.class_patterns {
            if pattern.is_match(&focus.class) || pattern.is_match(&focus.initial_class) {
                return SkipDecision {
                    skipped: true,
                    reason: format!("class pattern {}", pattern.as_str()),
                    rule_id: "class-pattern".to_string(),
                    phase,
                    evaluated_at: crate::daemon::config::now_iso(),
                };
            }
        }
        for pattern in &self.title_patterns {
            if pattern.is_match(&focus.title) || pattern.is_match(&focus.initial_title) {
                return SkipDecision {
                    skipped: true,
                    reason: format!("title pattern {}", pattern.as_str()),
                    rule_id: "title-pattern".to_string(),
                    phase,
                    evaluated_at: crate::daemon::config::now_iso(),
                };
            }
        }

        for rule in &self.rules {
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
                    evaluated_at: crate::daemon::config::now_iso(),
                };
            }
        }

        SkipDecision::allow(phase)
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

fn runtime_dir() -> PathBuf {
    match env::var("XDG_RUNTIME_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })),
    }
}

fn socket_path_in(runtime: &Path, instance: &str) -> PathBuf {
    runtime.join("hypr").join(instance).join(".socket.sock")
}

fn is_live_socket(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

/// Path for a single instance, without checking whether it is still alive.
pub fn socket_path(instance: &str) -> Result<PathBuf> {
    if let Ok(path) = env::var("HYPRRECAL_HYPR_SOCKET") {
        return Ok(PathBuf::from(path));
    }
    let instance = if instance.is_empty() {
        env::var("HYPRLAND_INSTANCE_SIGNATURE")?
    } else {
        instance.to_string()
    };
    Ok(socket_path_in(&runtime_dir(), &instance))
}

/// Resolve live Hyprland command sockets in priority order: explicit override,
/// live environment signature, configured instance, then discovered sockets.
/// A stale config signature can no longer pin focus to a compositor that is
/// gone. Fail closed with an actionable error when nothing is listening.
pub fn socket_candidates(instance: &str) -> Result<Vec<PathBuf>> {
    if let Ok(path) = env::var("HYPRRECAL_HYPR_SOCKET") {
        return Ok(vec![PathBuf::from(path)]);
    }

    let runtime = runtime_dir();
    let root = runtime.join("hypr");
    let mut signatures = Vec::new();
    if let Ok(sig) = env::var("HYPRLAND_INSTANCE_SIGNATURE")
        && !sig.is_empty()
    {
        signatures.push(sig);
    }
    if !instance.is_empty() {
        signatures.push(instance.to_string());
    }

    // Discovery is a fallback for restarts that changed the signature after
    // the daemon (and its environment) started. Order is deterministic so
    // retries are reproducible.
    let mut discovered = Vec::new();
    if let Ok(entries) = fs::read_dir(&root) {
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

/// Parse Hyprland's human-readable `activewindow` reply.
/// Kept separate from IPC so it is unit-testable without Hyprland.
pub fn parse_active_window(raw: &str) -> Result<FocusInfo> {
    let mut info = FocusInfo {
        timestamp: crate::daemon::config::now_iso(),
        ..Default::default()
    };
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
            info.workspace_name = ws.clone();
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
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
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
    let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).ok()?;
    let child = children.split_whitespace().next()?;
    let child_pid: i64 = child.parse().ok()?;
    let comm = fs::read_to_string(format!("/proc/{child_pid}/comm"))
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())?;
    let cwd = fs::read_link(format!("/proc/{child_pid}/cwd"))
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
        .filter(|path| !path.is_empty());
    Some((comm, cwd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::unix::net::UnixListener, sync::Mutex};

    // Serializes all tests that read or mutate Hyprland/XDG environment vars.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("hyprrecal-{name}-{}", std::process::id()))
    }

    fn restore_env(key: &str, value: Option<OsString>) {
        unsafe {
            match value {
                Some(v) => env::set_var(key, v),
                None => env::remove_var(key),
            }
        }
    }

    /// Clears the socket-related env vars and restores them on drop, including
    /// on panic, so tests cannot leak state into each other.
    struct EnvGuard {
        runtime: Option<OsString>,
        signature: Option<OsString>,
        socket: Option<OsString>,
    }

    impl EnvGuard {
        fn new() -> Self {
            let guard = Self {
                runtime: env::var_os("XDG_RUNTIME_DIR"),
                signature: env::var_os("HYPRLAND_INSTANCE_SIGNATURE"),
                socket: env::var_os("HYPRRECAL_HYPR_SOCKET"),
            };
            unsafe {
                env::remove_var("HYPRRECAL_HYPR_SOCKET");
                env::remove_var("HYPRLAND_INSTANCE_SIGNATURE");
            }
            guard
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            restore_env("XDG_RUNTIME_DIR", self.runtime.take());
            restore_env("HYPRLAND_INSTANCE_SIGNATURE", self.signature.take());
            restore_env("HYPRRECAL_HYPR_SOCKET", self.socket.take());
        }
    }

    fn make_socket(root: &Path, signature: &str) -> PathBuf {
        let dir = root.join("hypr").join(signature);
        fs::create_dir_all(&dir).unwrap();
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
    fn missing_socket_override_is_reported_as_unavailable() {
        let _lock = ENV_LOCK.lock().unwrap();
        let inference = FocusInference {
            instance: String::new(),
            socket_override: Some(PathBuf::from("/nonexistent/hyprrecal-test/.socket.sock")),
            rules: Vec::new(),
            skip_fullscreen: false,
            use_builtin: true,
            title_patterns: Vec::new(),
            class_patterns: Vec::new(),
        };
        // Propagate the error so the capture pipeline can fail closed.
        assert!(inference.current().is_err());
    }

    #[test]
    fn no_live_socket_fails_closed_with_actionable_error() {
        let _lock = ENV_LOCK.lock().unwrap();
        let dir = temp_dir("no-socket");
        fs::create_dir_all(&dir).unwrap();
        let _env = EnvGuard::new();
        unsafe { env::set_var("XDG_RUNTIME_DIR", &dir) };

        let error = socket_candidates("stale-signature")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("no live Hyprland IPC socket found"),
            "{error}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_config_instance_falls_back_to_discovered_socket() {
        let _lock = ENV_LOCK.lock().unwrap();
        let dir = temp_dir("discovery");
        fs::create_dir_all(&dir).unwrap();
        let _env = EnvGuard::new();
        unsafe { env::set_var("XDG_RUNTIME_DIR", &dir) };

        let live = make_socket(&dir, "live-signature");
        let candidates = socket_candidates("stale-signature").unwrap();
        assert_eq!(candidates, vec![live]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn live_environment_signature_wins_over_stale_config() {
        let _lock = ENV_LOCK.lock().unwrap();
        let dir = temp_dir("env-priority");
        fs::create_dir_all(&dir).unwrap();
        let _env = EnvGuard::new();
        unsafe {
            env::set_var("XDG_RUNTIME_DIR", &dir);
            env::set_var("HYPRLAND_INSTANCE_SIGNATURE", "env-signature");
        }

        let live = make_socket(&dir, "env-signature");
        let stale = make_socket(&dir, "config-signature");
        let candidates = socket_candidates("config-signature").unwrap();
        assert_eq!(candidates.first(), Some(&live));
        assert!(candidates.contains(&stale));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn explicit_socket_override_is_used_verbatim() {
        let _lock = ENV_LOCK.lock().unwrap();
        let custom = PathBuf::from("/tmp/hyprrecal-explicit.sock");
        let _env = EnvGuard::new();
        unsafe { env::set_var("HYPRRECAL_HYPR_SOCKET", &custom) };

        assert_eq!(socket_candidates("any-instance").unwrap(), vec![custom]);
    }

    #[test]
    fn socket_path_requires_instance_and_uses_explicit_instance() {
        let _lock = ENV_LOCK.lock().unwrap();
        let runtime = temp_dir("socket-path");
        let _env = EnvGuard::new();
        unsafe { env::set_var("XDG_RUNTIME_DIR", &runtime) };

        let empty = socket_path("");
        let explicit = socket_path("instance-abc");

        // No signature means no usable socket path, not a bogus path.
        assert!(empty.is_err());
        assert_eq!(
            explicit.unwrap(),
            runtime
                .join("hypr")
                .join("instance-abc")
                .join(".socket.sock")
        );
    }
}
