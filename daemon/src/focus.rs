//! Hyprland focused-window inference and skip-list evaluation.
//!
//! Uses the Hyprland UNIX command socket (no X11, no polling of X properties).
//! Results are typed and carry timestamps for time-backed records.

use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    collections::HashMap,
    env,
    fmt::Write as _,
    fs,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};
use tracing::debug;

use crate::config::{CompiledRule, Config};

#[derive(Debug, Clone, Default, Serialize)]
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
            evaluated_at: crate::config::now_iso(),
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
    /// None when no Hyprland instance is available; focus calls then fail and
    /// the capture pipeline fails closed.
    socket: Option<PathBuf>,
    /// Cause of an unusable socket path, kept for fail-closed diagnostics.
    socket_error: Option<String>,
    rules: Vec<CompiledRule>,
    skip_fullscreen: bool,
    use_builtin: bool,
    title_patterns: Vec<regex::Regex>,
    class_patterns: Vec<regex::Regex>,
}

impl FocusInference {
    pub fn new(cfg: &Config) -> Result<Self> {
        let (socket, socket_error) = match socket_path(&cfg.daemon.instance) {
            Ok(path) => (Some(path), None),
            Err(e) => {
                debug!(error = %e, "Hyprland focus unavailable; capture will fail closed");
                (None, Some(e.to_string()))
            }
        };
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
            socket,
            socket_error,
            rules,
            skip_fullscreen: cfg.privacy.skip_fullscreen,
            use_builtin: cfg.privacy.use_builtin_skip_rules,
            title_patterns,
            class_patterns,
        })
    }

    pub fn from_config_mut(&mut self, cfg: &Config) -> Result<()> {
        let (socket, socket_error) = match socket_path(&cfg.daemon.instance) {
            Ok(path) => (Some(path), None),
            Err(e) => {
                debug!(error = %e, "Hyprland focus unavailable; capture will fail closed");
                (None, Some(e.to_string()))
            }
        };
        self.socket = socket;
        self.socket_error = socket_error;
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

    /// Cause of an unusable focus socket, if any. Surfaces configuration
    /// errors instead of silently reporting "no compositor".
    pub fn focus_error(&self) -> Option<&str> {
        self.socket_error.as_deref()
    }

    fn query(&self, command: &str) -> Result<String> {
        let socket = self
            .socket
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Hyprland instance signature unavailable"))?;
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
                evaluated_at: crate::config::now_iso(),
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
                        evaluated_at: crate::config::now_iso(),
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
                    evaluated_at: crate::config::now_iso(),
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
                    evaluated_at: crate::config::now_iso(),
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
                    evaluated_at: crate::config::now_iso(),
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

pub fn socket_path(instance: &str) -> Result<PathBuf> {
    if let Ok(path) = env::var("HYPRRECAL_HYPR_SOCKET") {
        return Ok(PathBuf::from(path));
    }
    // A missing signature is an explicit error here. FocusInference handles it
    // by leaving its socket unset so the daemon can still start and fail closed.
    let instance = if instance.is_empty() {
        env::var("HYPRLAND_INSTANCE_SIGNATURE")?
    } else {
        instance.to_string()
    };
    let runtime = env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc::getuid() }));
    Ok(Path::new(&runtime)
        .join("hypr")
        .join(instance)
        .join(".socket.sock"))
}

/// Parse Hyprland's human-readable `activewindow` reply.
/// Kept separate from IPC so it is unit-testable without Hyprland.
pub fn parse_active_window(raw: &str) -> Result<FocusInfo> {
    let mut info = FocusInfo {
        timestamp: crate::config::now_iso(),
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

/// Best-effort process name from /proc for extra inference signal.
pub fn process_name(pid: i64) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    let comm = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(comm.trim().to_string())
}

#[allow(dead_code)]
pub fn describe_focus(focus: &FocusInfo) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "app={} class={}", focus.app_key(), focus.class);
    let _ = writeln!(out, "title={}", focus.title);
    let _ = writeln!(
        out,
        "workspace={} monitor={} pid={}",
        focus.workspace_id, focus.monitor, focus.pid
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Serializes all tests that read or mutate Hyprland/XDG environment vars.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn missing_socket_is_reported_as_unavailable() {
        let _guard = ENV_LOCK.lock().unwrap();
        let inference = FocusInference {
            socket: Some(std::path::PathBuf::from(
                "/nonexistent/hyprrecal-test/.socket.sock",
            )),
            socket_error: None,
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
    fn socket_error_cause_is_exposed() {
        let inference = FocusInference {
            socket: None,
            socket_error: Some("environment variable not found".to_string()),
            rules: Vec::new(),
            skip_fullscreen: false,
            use_builtin: true,
            title_patterns: Vec::new(),
            class_patterns: Vec::new(),
        };
        assert_eq!(
            inference.focus_error(),
            Some("environment variable not found")
        );
        assert!(inference.current().is_err());
    }

    #[test]
    fn socket_path_requires_instance_and_uses_explicit_instance() {
        // Env mutation is process-global; ENV_LOCK serializes it here and in
        // every other test that touches these variables.
        let _guard = ENV_LOCK.lock().unwrap();

        let runtime =
            std::env::temp_dir().join(format!("hyprrecal-socket-test-{}", std::process::id()));
        let prev_runtime = std::env::var_os("XDG_RUNTIME_DIR");
        let prev_socket = std::env::var_os("HYPRRECAL_HYPR_SOCKET");
        let prev_signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE");

        // SAFETY: ENV_LOCK serializes this test against other env-mutating
        // tests in this binary, and the original values are restored below.
        unsafe {
            std::env::remove_var("HYPRRECAL_HYPR_SOCKET");
            std::env::remove_var("HYPRLAND_INSTANCE_SIGNATURE");
            std::env::set_var("XDG_RUNTIME_DIR", &runtime);
        }

        let empty = socket_path("");
        let explicit = socket_path("instance-abc");

        // Restore the process environment before asserting.
        unsafe {
            match prev_runtime {
                Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
                None => std::env::remove_var("XDG_RUNTIME_DIR"),
            }
            match prev_socket {
                Some(v) => std::env::set_var("HYPRRECAL_HYPR_SOCKET", v),
                None => std::env::remove_var("HYPRRECAL_HYPR_SOCKET"),
            }
            match prev_signature {
                Some(v) => std::env::set_var("HYPRLAND_INSTANCE_SIGNATURE", v),
                None => std::env::remove_var("HYPRLAND_INSTANCE_SIGNATURE"),
            }
        }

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
