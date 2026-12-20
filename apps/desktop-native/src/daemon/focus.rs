//! Focused-window types, Hyprland reply parsing, and the skip policy.
//!
//! The transport that talks to the compositor and inspects processes lives in
//! `adapters::hyprland`. Everything here is pure: parsing works on the reply
//! text, and skip evaluation uses only the injected timestamp.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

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

impl SkipPolicy {
    /// Compile every rule and pattern once for one config snapshot.
    pub fn from_config(cfg: &Config) -> Result<Self> {
        let compiled = cfg.compile_skip_patterns()?;
        Ok(Self {
            rules: compiled.rules,
            skip_fullscreen: cfg.privacy.skip_fullscreen,
            use_builtin: cfg.privacy.use_builtin_skip_rules,
            title_patterns: compiled.title_patterns,
            class_patterns: compiled.class_patterns,
        })
    }

    /// Evaluate every phase. Allow rules override skip rules.
    pub fn evaluate_all(&self, focus: &FocusInfo, evaluated_at: &str) -> Vec<SkipDecision> {
        [
            SkipPhase::Capture,
            SkipPhase::Ocr,
            SkipPhase::Embedding,
            SkipPhase::Llm,
        ]
        .into_iter()
        .map(|phase| self.evaluate(focus, phase, evaluated_at))
        .collect()
    }

    /// Pure decision function: identical rules for every config snapshot,
    /// timestamp injected.
    pub fn evaluate(
        &self,
        focus: &FocusInfo,
        phase: SkipPhase,
        evaluated_at: &str,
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
                return SkipDecision::allow(phase, evaluated_at.to_string());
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
                evaluated_at: evaluated_at.to_string(),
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
                        evaluated_at: evaluated_at.to_string(),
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
                    evaluated_at: evaluated_at.to_string(),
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
                    evaluated_at: evaluated_at.to_string(),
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
                    evaluated_at: evaluated_at.to_string(),
                };
            }
        }

        SkipDecision::allow(phase, evaluated_at.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn skip_decisions_carry_the_injected_timestamp() {
        let policy = SkipPolicy::from_config(&Config::default()).unwrap();
        let decisions = policy.evaluate_all(&FocusInfo::default(), "1970-01-01T00:00:01.500Z");
        assert!(
            decisions
                .iter()
                .all(|d| d.evaluated_at == "1970-01-01T00:00:01.500Z")
        );
    }

    #[test]
    fn non_capture_skip_decisions_survive_when_capture_enforcement_is_off() {
        let mut cfg = Config::default();
        cfg.capture.enforce_skip_list = false;
        cfg.privacy.extra_skip_rules = vec![crate::daemon::config::SkipRule {
            id: "private".to_string(),
            title_regex: Some("secret".to_string()),
            skip_capture: true,
            skip_ocr: true,
            skip_embedding: true,
            skip_llm: true,
            reason: "private".to_string(),
            ..Default::default()
        }];
        let policy = SkipPolicy::from_config(&cfg).unwrap();
        let focus = FocusInfo {
            title: "secret notes".to_string(),
            ..Default::default()
        };
        let skips = policy.evaluate_all(&focus, "1970-01-01T00:00:00.000Z");
        // `enforce_skip_list` gates capture at the call site only; the OCR and
        // embedding decisions must remain so private windows are never inferred.
        assert!(skips.iter().any(|s| s.phase == SkipPhase::Ocr && s.skipped));
        assert!(
            skips
                .iter()
                .any(|s| s.phase == SkipPhase::Embedding && s.skipped)
        );
        assert!(skips.iter().any(|s| s.phase == SkipPhase::Llm && s.skipped));
    }
}
