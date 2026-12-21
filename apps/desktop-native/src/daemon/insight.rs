//! Event-derived work context: summary grouping, project rules, advisory
//! memory patterns and capture search.
//!
//! All functions here are pure or read-only over event payloads. They honor
//! canonical capture tombstones through [`records::join_capture_records`]
//! before exposing capture text or file paths.

use chrono::{DateTime, Timelike, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

use crate::daemon::{
    config::Config,
    focus::FocusInfo,
    records::{self, CaptureRecord},
};

/// Minimum gap between captures before two runs on the same app become two
/// activity groups.
const GROUP_GAP_MS: i64 = 15 * 60 * 1000;
/// Bound on per-run OCR text sent in one summary prompt context.
const MAX_RUN_OCR_CHARS: usize = 320;
/// Bound on titles kept per group in the stored summary payload.
const MAX_TITLES_PER_GROUP: usize = 5;
/// Bound on run ids kept per stored group or insight evidence list.
const MAX_EVIDENCE_RUN_IDS: usize = 20;

pub fn event_time_ms(event: &Value) -> Option<i64> {
    event
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|at| at.timestamp_millis())
}

fn parse_iso_ms(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.timestamp_millis())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn short_hash(text: &str, max_chars: usize) -> String {
    truncate_chars(text, max_chars)
}

fn run_window_summary(run: &CaptureRecord) -> String {
    let mut parts = Vec::new();
    if let Some(process) = &run.manifest.window.process
        && !process.is_empty()
    {
        parts.push(format!("process={process}"));
    }
    if let Some(tab) = &run.manifest.window.browser_tab
        && !tab.is_empty()
    {
        parts.push(format!("tab={}", short_hash(tab, 80)));
    }
    if let Some(child) = &run.manifest.window.terminal_child
        && !child.is_empty()
    {
        parts.push(format!("terminal_child={child}"));
    }
    if let Some(cwd) = &run.manifest.window.terminal_cwd
        && !cwd.is_empty()
    {
        parts.push(format!("cwd={}", short_hash(cwd, 80)));
    }
    parts.join(" ")
}

/// One capture run projected for summary prompts and activity groups.
#[derive(Debug, Clone)]
pub struct SummaryRun {
    pub run_id: String,
    pub timestamp_ms: i64,
    pub captured_at: String,
    pub app: String,
    pub class: String,
    pub title: String,
    pub workspace: i64,
    /// Focused window recorded in the capture manifest. LLM paths evaluate
    /// their per-phase skip rules against it before sending any context.
    pub focus: FocusInfo,
    pub window: String,
    pub ocr_text: String,
    pub regions: usize,
    pub original_stored: bool,
    pub raw_original_path: Option<String>,
}

impl SummaryRun {
    pub fn from_record(record: &CaptureRecord) -> Option<Self> {
        if !record.is_visible() || record.manifest.diff.is_idle {
            return None;
        }
        let manifest = &record.manifest;
        let timestamp_ms = parse_iso_ms(&manifest.captured_at)?;
        Some(Self {
            run_id: manifest.run_id.clone(),
            timestamp_ms,
            captured_at: manifest.captured_at.clone(),
            app: manifest.focus.app_key(),
            class: manifest.focus.class.clone(),
            title: manifest.focus.title.clone(),
            workspace: manifest.focus.workspace_id,
            focus: manifest.focus.clone(),
            window: run_window_summary(record),
            ocr_text: record.ocr_text(),
            regions: manifest.crops.len().max(manifest.diff.regions.len()),
            original_stored: manifest.original.stored && manifest.original.path.is_some(),
            raw_original_path: manifest.original.path.clone(),
        })
    }
}

/// Filter the canonical records to changed runs inside `[start_ms, end_ms]`.
/// Results are ordered oldest first and capped to the newest `max_runs`.
pub fn summary_runs(
    events: &[Value],
    start_ms: i64,
    end_ms: i64,
    max_runs: usize,
) -> Vec<SummaryRun> {
    summary_runs_allowed(events, start_ms, end_ms, max_runs, |_| true)
}

/// [`summary_runs`] for an LLM prompt: `allow` decides which runs may leave
/// the machine (the per-phase skip policy), and the cap applies after
/// filtering so excluded runs never crowd allowed ones out of the prompt.
pub fn summary_runs_allowed(
    events: &[Value],
    start_ms: i64,
    end_ms: i64,
    max_runs: usize,
    allow: impl Fn(&SummaryRun) -> bool,
) -> Vec<SummaryRun> {
    let mut runs: Vec<SummaryRun> = records::visible_records(events)
        .iter()
        .filter_map(SummaryRun::from_record)
        .filter(|run| run.timestamp_ms >= start_ms && run.timestamp_ms <= end_ms)
        .filter(|run| allow(run))
        .collect();
    runs.sort_by_key(|run| run.timestamp_ms);
    if runs.len() > max_runs {
        let keep_from = runs.len() - max_runs;
        runs.drain(..keep_from);
    }
    runs
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ActivityGroupSummary {
    pub app: String,
    pub class: String,
    pub started_at: String,
    pub ended_at: String,
    pub run_count: usize,
    pub titles: Vec<String>,
    pub ocr_excerpt: String,
}

/// Group ordered runs by app with a gap cutoff. Stored summaries keep only
/// metadata and a short OCR excerpt; prompts use the full bounded rendering.
pub fn group_activity(runs: &[SummaryRun], gap_ms: i64) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        let starts_new = current.last().is_some_and(|&last| {
            let prev = &runs[last];
            prev.app != run.app
                || prev.class != run.class
                || run.timestamp_ms.saturating_sub(prev.timestamp_ms) > gap_ms
        });
        if starts_new && !current.is_empty() {
            groups.push(std::mem::take(&mut current));
        }
        current.push(index);
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
}

/// Stored summary payload groups: bounded titles and (optionally) an OCR
/// excerpt per group, controlled by `summaries.include_ocr_text`.
pub fn activity_summaries(
    runs: &[SummaryRun],
    max_groups: usize,
    include_ocr_text: bool,
) -> Vec<ActivityGroupSummary> {
    let groups = group_activity(runs, GROUP_GAP_MS);
    groups
        .iter()
        .take(max_groups)
        .filter_map(|indices| {
            let first = runs.get(*indices.first()?)?;
            let last = runs.get(*indices.last()?)?;
            let mut titles: Vec<String> = Vec::new();
            let mut excerpt = String::new();
            for &index in indices {
                let run = &runs[index];
                if !run.title.trim().is_empty()
                    && !titles.iter().any(|t| t == run.title.trim())
                    && titles.len() < MAX_TITLES_PER_GROUP
                {
                    titles.push(short_hash(&run.title, 120));
                }
                if include_ocr_text
                    && !run.ocr_text.trim().is_empty()
                    && excerpt.chars().count() < 240
                {
                    if !excerpt.is_empty() {
                        excerpt.push(' ');
                    }
                    excerpt.push_str(&short_hash(&run.ocr_text, 120));
                }
            }
            Some(ActivityGroupSummary {
                app: first.app.clone(),
                class: first.class.clone(),
                started_at: first.captured_at.clone(),
                ended_at: last.captured_at.clone(),
                run_count: indices.len(),
                titles,
                ocr_excerpt: truncate_chars(&excerpt, 240),
            })
        })
        .collect()
}

/// Bounded prompt context for one summary request.
#[derive(Debug, Clone)]
pub struct PromptContext {
    pub text: String,
    pub included_run_ids: Vec<String>,
    pub total_runs: usize,
    pub truncated: bool,
}

/// Render a prompt context with one line per run, bounded by
/// `max_context_chars`. Only included runs can be curated later. OCR text and
/// region counts are included only when their summary config flags are on.
pub fn summary_prompt_context(
    runs: &[SummaryRun],
    max_context_chars: usize,
    include_ocr_text: bool,
    include_diff_regions: bool,
) -> PromptContext {
    let mut out = String::new();
    let mut included = Vec::new();
    let mut truncated = false;
    let groups = group_activity(runs, GROUP_GAP_MS);
    'outer: for indices in groups {
        let Some(&first_index) = indices.first() else {
            continue;
        };
        let Some(&last_index) = indices.last() else {
            continue;
        };
        let first = &runs[first_index];
        let last = &runs[last_index];
        let header = format!(
            "\n[activity app={} class={} runs={} {} -> {}]\n",
            short_hash(&first.app, 40),
            short_hash(&first.class, 60),
            indices.len(),
            first.captured_at,
            last.captured_at
        );
        if out.chars().count() + header.chars().count() > max_context_chars {
            truncated = true;
            break;
        }
        out.push_str(&header);
        for &index in &indices {
            let run = &runs[index];
            let mut parts = vec![
                format!("run={}", run.run_id),
                format!("at={}", run.captured_at),
                format!("app={}", short_hash(&run.app, 40)),
                format!("title=\"{}\"", short_hash(&run.title, 140)),
                format!("workspace={}", run.workspace),
                format!("window=[{}]", run.window),
                format!(
                    "stored_original={}",
                    if run.original_stored { "yes" } else { "no" }
                ),
            ];
            if include_diff_regions {
                parts.push(format!("regions={}", run.regions));
            }
            if include_ocr_text {
                let ocr = if run.ocr_text.trim().is_empty() {
                    "(no OCR text)".to_string()
                } else {
                    short_hash(&run.ocr_text, MAX_RUN_OCR_CHARS)
                };
                parts.push(format!("ocr=\"{}\"", ocr.replace(['\n', '\r', '"'], " ")));
            }
            let line = format!("{}\n", parts.join(" "));
            if out.chars().count() + line.chars().count() > max_context_chars {
                truncated = true;
                break 'outer;
            }
            out.push_str(&line);
            included.push(run.run_id.clone());
        }
    }
    PromptContext {
        text: out,
        included_run_ids: included,
        total_runs: runs.len(),
        truncated,
    }
}

/// Match one predefined project rule against a run's class, title and
/// workspace. All non-empty fields in a rule must match.
#[derive(Debug, Clone)]
pub struct CompiledProjectRule {
    pub name: String,
    pub class: Option<Regex>,
    pub title: Option<Regex>,
    pub workspace: Option<i64>,
    pub priority: i32,
}

impl CompiledProjectRule {
    // Matching is performed in `match_project_rules` so workspace, class and
    // title filters can be skipped when not configured.
}

/// Compile project rules ordered by descending priority. Invalid regexes are
/// skipped here; config validation reports them at load time via tests.
pub fn compile_project_rules(cfg: &Config) -> Vec<CompiledProjectRule> {
    let mut out: Vec<CompiledProjectRule> = cfg
        .project_tracking
        .predefined_rules
        .iter()
        .filter_map(|rule| {
            let name = rule.name.trim();
            if name.is_empty() {
                return None;
            }
            let class = match rule.class_regex.as_deref().map(str::trim) {
                Some(pattern) if !pattern.is_empty() => Some(Regex::new(pattern).ok()?),
                _ => None,
            };
            let title = match rule.title_regex.as_deref().map(str::trim) {
                Some(pattern) if !pattern.is_empty() => Some(Regex::new(pattern).ok()?),
                _ => None,
            };
            if class.is_none() && title.is_none() && rule.workspace.is_none() {
                return None;
            }
            Some(CompiledProjectRule {
                name: name.to_string(),
                class,
                title,
                workspace: rule.workspace,
                priority: rule.priority,
            })
        })
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.priority));
    out
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProjectRuleMatch {
    pub name: String,
    pub confidence: f32,
    pub reason: String,
    pub priority: i32,
    pub match_count: usize,
    pub evidence_run_ids: Vec<String>,
}

/// Apply predefined rules to recent changed runs. The highest-priority rule
/// with at least one match wins; ties break on match count.
pub fn match_project_rules(
    cfg: &Config,
    events: &[Value],
    start_ms: i64,
    end_ms: i64,
) -> Option<ProjectRuleMatch> {
    let rules = compile_project_rules(cfg);
    if rules.is_empty() {
        return None;
    }
    let runs = summary_runs(events, start_ms, end_ms, 500);
    if runs.is_empty() {
        return None;
    }
    let mut best: Option<ProjectRuleMatch> = None;
    for rule in rules {
        let mut matched: Vec<&SummaryRun> = Vec::new();
        for run in &runs {
            let workspace_ok = rule.workspace.is_none_or(|w| w == run.workspace);
            if !workspace_ok {
                continue;
            }
            if let Some(class) = &rule.class
                && !class.is_match(&run.class)
            {
                continue;
            }
            if let Some(title) = &rule.title
                && !title.is_match(&run.title)
            {
                continue;
            }
            matched.push(run);
        }
        if matched.is_empty() {
            continue;
        }
        let evidence: Vec<String> = matched
            .iter()
            .rev()
            .take(MAX_EVIDENCE_RUN_IDS)
            .map(|run| run.run_id.clone())
            .collect();
        let candidate = ProjectRuleMatch {
            name: rule.name.clone(),
            confidence: 1.0,
            reason: format!(
                "Predefined rule matched {} capture run(s) ({})",
                matched.len(),
                describe_rule(&rule)
            ),
            priority: rule.priority,
            match_count: matched.len(),
            evidence_run_ids: evidence,
        };
        let replace = match &best {
            None => true,
            Some(current) => {
                candidate.priority > current.priority
                    || (candidate.priority == current.priority
                        && candidate.match_count > current.match_count)
            }
        };
        if replace {
            best = Some(candidate);
        }
    }
    best
}

fn describe_rule(rule: &CompiledProjectRule) -> String {
    let mut parts = Vec::new();
    if let Some(class) = &rule.class {
        parts.push(format!("class /{}/", class.as_str()));
    }
    if let Some(title) = &rule.title {
        parts.push(format!("title /{}/", title.as_str()));
    }
    if let Some(workspace) = rule.workspace {
        parts.push(format!("workspace {workspace}"));
    }
    parts.join(", ")
}

/// Compact recent run context for AI project inference. No local file paths
/// are included. `allow` filters runs whose skip rules disable LLM context.
pub fn project_prompt_context(
    events: &[Value],
    start_ms: i64,
    end_ms: i64,
    allow: impl Fn(&SummaryRun) -> bool,
) -> String {
    let runs = summary_runs_allowed(events, start_ms, end_ms, 40, allow);
    let mut out = String::new();
    for run in &runs {
        let line = format!(
            "at={} app={} class={} title=\"{}\" workspace={} ocr=\"{}\"\n",
            run.captured_at,
            short_hash(&run.app, 40),
            short_hash(&run.class, 60),
            short_hash(&run.title, 140),
            run.workspace,
            short_hash(&run.ocr_text, 160).replace(['\n', '\r', '"'], " "),
        );
        if out.chars().count() + line.chars().count() > 6_000 {
            break;
        }
        out.push_str(&line);
    }
    out
}

// ---------------------------------------------------------------------------
// Memory patterns
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MemoryPattern {
    /// Stable technical name, e.g. `rabbit_hole`, `context_switching`.
    pub pattern: String,
    pub title: String,
    pub confidence: f32,
    pub observed_count: usize,
    pub evidence_run_ids: Vec<String>,
    pub suggestion: String,
}

/// Advice-only analysis over recent visible transitions. It never mutates
/// config, projects or notes. Confidence and evidence thresholds are explicit
/// so the caller can filter with `memory.min_confidence` and `memory.min_runs`.
pub fn analyze_memory_patterns(
    events: &[Value],
    start_ms: i64,
    end_ms: i64,
    offset_minutes: i32,
    min_runs: usize,
    min_confidence: f32,
) -> (Vec<MemoryPattern>, usize) {
    let mut runs: Vec<SummaryRun> = records::visible_records(events)
        .iter()
        .filter_map(SummaryRun::from_record)
        .filter(|run| run.timestamp_ms >= start_ms && run.timestamp_ms <= end_ms)
        .collect();
    runs.sort_by_key(|run| run.timestamp_ms);
    let mut patterns: Vec<MemoryPattern> = Vec::new();
    if runs.len() < min_runs.max(1) {
        return (patterns, runs.len());
    }
    let sessions = build_sessions(&runs);
    if let Some(pattern) = rabbit_hole_pattern(&runs, &sessions, start_ms, min_confidence) {
        patterns.push(pattern);
    }
    if let Some(pattern) = switching_pattern(&runs, min_runs, end_ms, min_confidence) {
        patterns.push(pattern);
    }
    if let Some(pattern) = fragmented_pattern(&runs, &sessions, min_runs, min_confidence) {
        patterns.push(pattern);
    }
    if let Some(pattern) = late_night_pattern(&runs, offset_minutes, min_runs, min_confidence) {
        patterns.push(pattern);
    }
    if let Some(pattern) = recurring_context_pattern(&runs, &sessions, min_confidence) {
        patterns.push(pattern);
    }
    patterns.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
    patterns.truncate(5);
    (patterns, runs.len())
}

/// Consecutive runs on the same app with gaps under 15 minutes.
fn build_sessions(runs: &[SummaryRun]) -> Vec<(usize, usize, i64, String)> {
    let mut sessions: Vec<(usize, usize, i64, String)> = Vec::new();
    let mut start = 0usize;
    for i in 1..=runs.len() {
        let boundary = i == runs.len()
            || runs[i].app != runs[i - 1].app
            || runs[i]
                .timestamp_ms
                .saturating_sub(runs[i - 1].timestamp_ms)
                > GROUP_GAP_MS;
        if boundary {
            let duration = runs[i - 1]
                .timestamp_ms
                .saturating_sub(runs[start].timestamp_ms)
                + 60_000; // one capture interval minimum
            sessions.push((start, i, duration, runs[start].app.clone()));
            start = i;
        }
    }
    sessions
}

/// A long continuous session on one app/context.
fn rabbit_hole_pattern(
    runs: &[SummaryRun],
    sessions: &[(usize, usize, i64, String)],
    start_ms: i64,
    min_confidence: f32,
) -> Option<MemoryPattern> {
    let (s, e, duration_ms, app) = sessions
        .iter()
        .filter(|(s, e, _, _)| e - s >= 4 && runs[*s].timestamp_ms >= start_ms)
        .max_by_key(|(_, _, duration, _)| *duration)?;
    let minutes = (*duration_ms as f64 / 60_000.0).max(1.0);
    if minutes < 45.0 {
        return None;
    }
    let confidence = (0.55 + minutes / 240.0).min(0.95) as f32;
    if confidence < min_confidence {
        return None;
    }
    let evidence: Vec<String> = runs[*s..*e]
        .iter()
        .take(MAX_EVIDENCE_RUN_IDS)
        .map(|run| run.run_id.clone())
        .collect();
    Some(MemoryPattern {
        pattern: "rabbit_hole".into(),
        title: "Long uninterrupted session".into(),
        confidence,
        observed_count: e - s,
        evidence_run_ids: evidence,
        suggestion: format!(
            "You worked about {:.0} minutes in {}. Consider a short break or writing down the next step so the block stays deliberate.",
            minutes, app
        ),
    })
}

/// Context switching / attention residue across the window.
fn switching_pattern(
    runs: &[SummaryRun],
    min_runs: usize,
    end_ms: i64,
    min_confidence: f32,
) -> Option<MemoryPattern> {
    let switches = runs
        .windows(2)
        .filter(|pair| pair[0].app != pair[1].app)
        .count();
    let active_hours = (runs
        .last()
        .map(|r| r.timestamp_ms)
        .unwrap_or(end_ms)
        .saturating_sub(runs[0].timestamp_ms) as f64
        / 3_600_000.0)
        .max(0.25);
    let switches_per_hour = switches as f64 / active_hours;
    if switches < min_runs.max(8) || switches_per_hour < 8.0 {
        return None;
    }
    let confidence = (switches_per_hour / 30.0).clamp(0.5, 0.9) as f32;
    if confidence < min_confidence {
        return None;
    }
    let evidence: Vec<String> = runs
        .windows(2)
        .filter(|pair| pair[0].app != pair[1].app)
        .take(MAX_EVIDENCE_RUN_IDS)
        .map(|pair| pair[1].run_id.clone())
        .collect();
    Some(MemoryPattern {
        pattern: "context_switching".into(),
        title: "Frequent context switching".into(),
        confidence,
        observed_count: switches,
        evidence_run_ids: evidence,
        suggestion: format!(
            "You switched apps about {:.0} times per hour. Batch similar tasks into one block and close extra windows to reduce attention residue.",
            switches_per_hour
        ),
    })
}

/// Many very short sessions.
fn fragmented_pattern(
    runs: &[SummaryRun],
    sessions: &[(usize, usize, i64, String)],
    min_runs: usize,
    min_confidence: f32,
) -> Option<MemoryPattern> {
    if sessions.len() < min_runs.max(4) {
        return None;
    }
    let avg_min = sessions
        .iter()
        .map(|(_, _, ms, _)| *ms as f64 / 60_000.0)
        .sum::<f64>()
        / sessions.len() as f64;
    if avg_min >= 4.0 {
        return None;
    }
    let confidence = ((4.0 - avg_min) / 4.0 * 0.75 + 0.3).clamp(0.4, 0.85) as f32;
    if confidence < min_confidence {
        return None;
    }
    let evidence: Vec<String> = sessions
        .iter()
        .take(MAX_EVIDENCE_RUN_IDS)
        .map(|(s, _, _, _)| runs[*s].run_id.clone())
        .collect();
    Some(MemoryPattern {
        pattern: "fragmented_focus".into(),
        title: "Short fragmented sessions".into(),
        confidence,
        observed_count: sessions.len(),
        evidence_run_ids: evidence,
        suggestion: "Sessions averaged under four minutes. Pick one small task and protect a 25-minute block for it.".into(),
    })
}

/// Late-night activity relative to the configured offset.
fn late_night_pattern(
    runs: &[SummaryRun],
    offset_minutes: i32,
    min_runs: usize,
    min_confidence: f32,
) -> Option<MemoryPattern> {
    let late_runs: Vec<&SummaryRun> = runs
        .iter()
        .filter(|run| {
            let local = DateTime::<Utc>::from_timestamp_millis(run.timestamp_ms)
                .map(|utc| utc + chrono::Duration::minutes(i64::from(offset_minutes)));
            local.is_some_and(|dt| dt.hour() >= 22 || dt.hour() < 5)
        })
        .collect();
    let late_threshold = min_runs.max(3) / 2;
    if late_runs.len() < late_threshold.max(3) {
        return None;
    }
    let share = late_runs.len() as f64 / runs.len() as f64;
    let confidence = (0.55 + share * 0.4).min(0.9) as f32;
    if confidence < min_confidence {
        return None;
    }
    Some(MemoryPattern {
        pattern: "late_night_activity".into(),
        title: "Work late in the day".into(),
        confidence,
        observed_count: late_runs.len(),
        evidence_run_ids: late_runs
            .iter()
            .take(MAX_EVIDENCE_RUN_IDS)
            .map(|run| run.run_id.clone())
            .collect(),
        suggestion: "Several captures happened after 22:00 local time. Schedule demanding work earlier tomorrow and leave a clear stopping point tonight.".into(),
    })
}

/// Returning to the same title across sessions.
fn recurring_context_pattern(
    runs: &[SummaryRun],
    sessions: &[(usize, usize, i64, String)],
    min_confidence: f32,
) -> Option<MemoryPattern> {
    let mut title_sessions: HashMap<&str, HashSet<usize>> = HashMap::new();
    for (session_idx, (start_idx, end_idx, _, _)) in sessions.iter().enumerate() {
        let mut titles_in_session: HashSet<&str> = HashSet::new();
        for run in &runs[*start_idx..*end_idx] {
            let title = run.title.trim();
            if !title.is_empty() {
                titles_in_session.insert(title);
            }
        }
        for title in titles_in_session {
            title_sessions.entry(title).or_default().insert(session_idx);
        }
    }
    let (title, session_ids) = title_sessions
        .iter()
        .filter(|(_, ids)| ids.len() >= 3)
        .max_by_key(|(_, ids)| ids.len())?;
    let evidence: Vec<String> = runs
        .iter()
        .filter(|run| run.title.trim() == title.trim())
        .take(MAX_EVIDENCE_RUN_IDS)
        .map(|run| run.run_id.clone())
        .collect();
    if evidence.len() < 3 {
        return None;
    }
    let confidence = (0.5 + session_ids.len() as f32 * 0.05).min(0.8);
    if confidence < min_confidence {
        return None;
    }
    Some(MemoryPattern {
        pattern: "recurring_context".into(),
        title: "Recurring window or task".into(),
        confidence,
        observed_count: session_ids.len(),
        evidence_run_ids: evidence,
        suggestion: format!(
            "You returned to \"{}\" in {} separate sessions. If it is still open, decide whether to finish it now or park it in a note.",
            short_hash(title, 60),
            session_ids.len()
        ),
    })
}

/// Count summary events in the window for traceability in a memory job.
pub fn count_events_in_window(events: &[Value], kind: &str, start_ms: i64, end_ms: i64) -> usize {
    events
        .iter()
        .filter(|event| {
            event.get("event_type").and_then(Value::as_str) == Some(kind)
                && event_time_ms(event).is_some_and(|ms| ms >= start_ms && ms <= end_ms)
        })
        .count()
}

// ---------------------------------------------------------------------------
// Capture search
// ---------------------------------------------------------------------------

fn tokenize(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|token| token.len() >= 2)
        .map(str::to_string)
        .collect()
}

/// Keyword score over a capture record's context and OCR text. Used by local
/// chat and MCP tools as a lightweight fallback that needs no embedding call.
pub fn capture_matches_query(record: &CaptureRecord, query: &str) -> bool {
    if !record.is_visible() {
        return false;
    }
    let haystack = format!(
        "{} {} {} {} {} {} {}",
        record.manifest.focus.class,
        record.manifest.focus.title,
        record.manifest.focus.workspace_id,
        record.manifest.focus.workspace_name,
        record.manifest.window.process.as_deref().unwrap_or(""),
        record.manifest.window.browser_tab.as_deref().unwrap_or(""),
        record.ocr_text()
    )
    .to_lowercase();
    let tokens = tokenize(query);
    if tokens.is_empty() {
        return !query.trim().is_empty() && haystack.contains(&query.trim().to_lowercase());
    }
    tokens.iter().any(|token| haystack.contains(token))
}

/// Search visible capture records for chat/MCP output. Returns structured
/// records with short OCR excerpts and stored artifact references (never
/// tombstoned origins).
pub fn search_capture_events(events: &[Value], query: &str, limit: usize) -> Vec<Value> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    let tokens = tokenize(query);
    let limit = limit.clamp(1, 32);
    let mut scored: Vec<(usize, i64, Value)> = Vec::new();
    for record in records::visible_records(events) {
        if !capture_matches_query(&record, query) {
            continue;
        }
        let haystack = format!(
            "{} {} {}",
            record.manifest.focus.class,
            record.manifest.focus.title,
            record.ocr_text()
        )
        .to_lowercase();
        let score = tokens
            .iter()
            .filter(|token| haystack.contains(token.as_str()))
            .count()
            + usize::from(haystack.contains(&query.trim().to_lowercase()));
        let timestamp_ms = parse_iso_ms(&record.manifest.captured_at).unwrap_or(0);
        let crops: Vec<String> = record
            .manifest
            .crops
            .iter()
            .take(4)
            .map(|crop| crop.path.clone())
            .collect();
        scored.push((
            score,
            timestamp_ms,
            json!({
                "run_id": record.manifest.run_id,
                "captured_at": record.manifest.captured_at,
                "class": record.manifest.focus.class,
                "title": record.manifest.focus.title,
                "workspace": record.manifest.focus.workspace_id,
                "app": record.manifest.focus.app_key(),
                "ocr_excerpt": truncate_chars(&record.ocr_text(), 300),
                "original_stored": record.manifest.original.stored,
                "original_path": record.manifest.original.path,
                "crops": crops,
                "trigger": record.manifest.trigger,
                "score": score,
            }),
        ));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, value)| value)
        .collect()
}

/// All run ids whose capture matches `query`. Unlike
/// `search_capture_events`, this does not cap the result, so a UI filter can
/// show every matching row in the bounded event tail.
pub fn matching_capture_run_ids(events: &[Value], query: &str) -> HashSet<String> {
    if query.trim().is_empty() {
        return HashSet::new();
    }
    records::visible_records(events)
        .into_iter()
        .filter(|record| capture_matches_query(record, query))
        .map(|record| record.manifest.run_id)
        .collect()
}

/// Build a structured capture record (manifest, OCR text, artifacts) for a
/// single run id from the provided event slice.
pub fn capture_detail(events: &[Value], run_id: &str) -> Option<Value> {
    let record = records::visible_records(events)
        .into_iter()
        .find(|record| record.manifest.run_id == run_id)?;
    let ocr: Vec<Value> = record
        .ocr
        .iter()
        .map(|entry| {
            json!({
                "text": entry.text,
                "confidence": entry.confidence,
                "language": entry.language,
                "crop_path": entry.crop_path,
                "cached": entry.cached,
            })
        })
        .collect();
    Some(json!({
        "run_id": record.manifest.run_id,
        "captured_at": record.manifest.captured_at,
        "trigger": record.manifest.trigger,
        "focus": record.manifest.focus,
        "window": record.manifest.window,
        "original": record.manifest.original,
        "original_deleted": record.original_deleted,
        "crops": record.manifest.crops,
        "diff": record.manifest.diff,
        "ocr": ocr,
        "ocr_text": record.ocr_text(),
        "embeddings": record.embeddings,
    }))
}

/// Bound on summary text exposed through list/summary projections.
const MAX_PROJECTION_SUMMARY_CHARS: usize = 4_000;

/// Extract readable text from a summary content value (string, array or
/// object with common text keys).
pub fn summary_content_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.trim().to_string(),
        Value::Array(items) => items
            .iter()
            .map(summary_content_text)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            for key in ["summary", "content", "text", "description"] {
                if let Some(inner) = map.get(key) {
                    let text = summary_content_text(inner);
                    if !text.is_empty() {
                        return text;
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

/// Bounded, projected summary records for chat tools and the MCP server.
pub fn summary_events(events: &[Value], period: Option<&str>, limit: usize) -> Vec<Value> {
    let limit = limit.clamp(1, 20);
    let mut out = Vec::new();
    for event in events.iter().rev() {
        if event.get("event_type").and_then(Value::as_str) != Some("summary") {
            continue;
        }
        let payload = event.get("payload").unwrap_or(&Value::Null);
        let summary_period = payload
            .get("period")
            .and_then(Value::as_str)
            .unwrap_or("summary");
        if let Some(filter) = period
            && !filter.is_empty()
            && summary_period != filter
        {
            continue;
        }
        out.push(json!({
            "period": summary_period,
            "generated_at": payload
                .get("generated_at")
                .and_then(Value::as_str)
                .or_else(|| event.get("timestamp").and_then(Value::as_str)),
            "starts_at": payload.get("starts_at").and_then(Value::as_str),
            "ends_at": payload.get("ends_at").and_then(Value::as_str),
            "minutes": payload.get("minutes").and_then(Value::as_u64),
            "content": truncate_chars(
                &summary_content_text(payload.get("content").unwrap_or(&Value::Null)),
                MAX_PROJECTION_SUMMARY_CHARS,
            ),
            "highlights": payload.get("highlights").cloned().unwrap_or(Value::Null),
            "model": payload.get("model").and_then(Value::as_str),
            "run_count": payload.get("run_count").and_then(Value::as_u64),
            "curation": payload.get("curation").cloned().unwrap_or(Value::Null),
            "activity_group_count": payload
                .get("activity_groups")
                .and_then(Value::as_array)
                .map(Vec::len),
        }));
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Bounded project inference projections for chat tools and MCP.
pub fn project_events(events: &[Value], limit: usize) -> Vec<Value> {
    let limit = limit.clamp(1, 50);
    let mut out = Vec::new();
    for event in events.iter().rev() {
        if event.get("event_type").and_then(Value::as_str) != Some("project_inference") {
            continue;
        }
        let payload = event.get("payload").unwrap_or(&Value::Null);
        let project = payload.get("project");
        let name = project
            .and_then(|p| p.get("name").or_else(|| p.as_str().map(|_| p)))
            .and_then(Value::as_str)
            .or_else(|| payload.get("name").and_then(Value::as_str))
            .or_else(|| payload.get("project_name").and_then(Value::as_str))
            .unwrap_or("");
        let confidence = payload
            .get("confidence")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let threshold = payload
            .get("threshold")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let accepted = payload
            .get("accepted")
            .and_then(Value::as_bool)
            .unwrap_or(confidence >= threshold);
        out.push(json!({
            "name": name,
            "timestamp": payload
                .get("timestamp")
                .and_then(Value::as_str)
                .or_else(|| event.get("timestamp").and_then(Value::as_str)),
            "confidence": confidence,
            "threshold": threshold,
            "accepted": accepted,
            "reason": payload.get("reason").and_then(Value::as_str),
            "source": payload.get("source").and_then(Value::as_str),
            "match_count": payload.get("match_count").and_then(Value::as_u64),
            "evidence_run_ids": payload.get("evidence_run_ids").cloned().unwrap_or(Value::Null),
        }));
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Bounded advisory memory insight projections for chat tools and MCP.
pub fn memory_insight_events(events: &[Value], limit: usize) -> Vec<Value> {
    let limit = limit.clamp(1, 20);
    let mut out = Vec::new();
    for event in events.iter().rev() {
        if event.get("event_type").and_then(Value::as_str) != Some("memory_insight") {
            continue;
        }
        let payload = event.get("payload").unwrap_or(&Value::Null);
        out.push(json!({
            "generated_at": payload
                .get("generated_at")
                .and_then(Value::as_str)
                .or_else(|| event.get("timestamp").and_then(Value::as_str)),
            "window_start": payload.get("window_start").and_then(Value::as_str),
            "window_end": payload.get("window_end").and_then(Value::as_str),
            "lookback_days": payload.get("lookback_days").and_then(Value::as_u64),
            "run_count": payload.get("run_count").and_then(Value::as_u64),
            "summary_count": payload.get("summary_count").and_then(Value::as_u64),
            "source": payload.get("source").and_then(Value::as_str),
            "advisory": payload.get("advisory").and_then(Value::as_bool),
            "patterns": payload.get("patterns").cloned().unwrap_or(Value::Null),
        }));
        if out.len() >= limit {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{
        config::ProjectRule,
        diff::{DiffAlgorithm, DiffStats},
        focus::{FocusInfo, WindowContext},
        records::{CaptureManifest, OriginalImage},
    };
    use serde_json::json;

    fn manifest(run_id: &str, at: &str, class: &str, title: &str, idle: bool) -> Value {
        serde_json::to_value(CaptureManifest {
            schema_version: 1,
            run_id: run_id.to_string(),
            captured_at: at.to_string(),
            trigger: "interval".to_string(),
            focus: FocusInfo {
                timestamp: at.to_string(),
                class: class.to_string(),
                title: title.to_string(),
                initial_title: title.to_string(),
                workspace_id: 1,
                workspace_name: "1".to_string(),
                pid: 1,
                ..Default::default()
            },
            window: WindowContext {
                process: Some("proc".to_string()),
                ..Default::default()
            },
            original: OriginalImage {
                width: 10,
                height: 10,
                sha256: "sha".to_string(),
                bytes: 1,
                stored: true,
                path: Some(format!("/data/frames/{run_id}.png")),
                retention_mode: "curated".to_string(),
            },
            crops: Vec::new(),
            diff: DiffStats {
                algorithm: DiffAlgorithm::AbsDiff,
                width: 10,
                height: 10,
                threshold: 12,
                changed_pixels: if idle { 0 } else { 10 },
                changed_ratio: 0.1,
                components: 1,
                is_idle: idle,
                regions: Vec::new(),
                computed_at: at.to_string(),
            },
        })
        .unwrap()
    }

    fn event(kind: &str, at: &str, payload: Value) -> Value {
        json!({"seq": 1, "timestamp": at, "event_type": kind, "payload": payload})
    }

    fn sample_events() -> Vec<Value> {
        vec![
            event(
                "capture_manifest",
                "2026-01-02T10:00:00Z",
                manifest(
                    "r1",
                    "2026-01-02T10:00:00Z",
                    "dev.zed.Zed",
                    "main.rs",
                    false,
                ),
            ),
            event(
                "ocr_result",
                "2026-01-02T10:00:01Z",
                json!({"run_id": "r1", "text": "fn main hello"}),
            ),
            event(
                "capture_manifest",
                "2026-01-02T10:10:00Z",
                manifest("r2", "2026-01-02T10:10:00Z", "firefox", "Docs", false),
            ),
            event(
                "ocr_result",
                "2026-01-02T10:10:01Z",
                json!({"run_id": "r2", "text": "tokio docs"}),
            ),
            event(
                "capture_manifest",
                "2026-01-02T10:20:00Z",
                manifest("r3", "2026-01-02T10:20:00Z", "dev.zed.Zed", "lib.rs", false),
            ),
            event(
                "capture_manifest",
                "2026-01-02T10:30:00Z",
                manifest("r4", "2026-01-02T10:30:00Z", "dev.zed.Zed", "idle", true),
            ),
        ]
    }

    #[test]
    fn summary_runs_filter_time_idle_and_apply_limit() {
        let events = sample_events();
        let start = parse_iso_ms("2026-01-02T10:00:00Z").unwrap();
        let end = parse_iso_ms("2026-01-02T10:30:00Z").unwrap();
        let runs = summary_runs(&events, start, end, 10);
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0].run_id, "r1");
        assert_eq!(runs[0].ocr_text, "fn main hello");
        let limited = summary_runs(&events, start, end, 2);
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].run_id, "r2");
    }

    #[test]
    fn groups_activity_by_app_and_gap_and_bounds_prompt_context() {
        let events = sample_events();
        let start = parse_iso_ms("2026-01-02T10:00:00Z").unwrap();
        let end = parse_iso_ms("2026-01-02T10:30:00Z").unwrap();
        let runs = summary_runs(&events, start, end, 10);
        let groups = group_activity(&runs, GROUP_GAP_MS);
        assert_eq!(groups.len(), 3); // zed, firefox, zed (gap exceeded)
        let summaries = activity_summaries(&runs, 10, true);
        assert_eq!(summaries[0].app, "zed");
        assert_eq!(summaries[1].app, "firefox");
        assert!(summaries[0].ocr_excerpt.contains("hello"));

        let context = summary_prompt_context(&runs, 10_000, true, true);
        assert_eq!(context.included_run_ids.len(), 3);
        assert!(!context.truncated);
        assert!(context.text.contains("stored_original=yes"));
        assert!(context.text.contains("ocr="));

        let tiny = summary_prompt_context(&runs, 100, true, true);
        assert!(tiny.included_run_ids.is_empty());
        assert!(tiny.truncated);

        let redacted = summary_prompt_context(&runs, 10_000, false, false);
        assert!(!redacted.text.contains("ocr="));
        assert!(!redacted.text.contains("regions="));
        assert!(
            activity_summaries(&runs, 10, false)[0]
                .ocr_excerpt
                .is_empty()
        );
    }

    #[test]
    fn tombstones_hide_runs_from_summary_and_search() {
        use crate::adapters::runtime::FixedClock;
        let fixed = FixedClock(1_767_302_400_000); // 2026-01-02T12:00:00Z
        let mut events = sample_events();
        events.push(event(
            "capture_deleted",
            "2026-01-02T11:00:00Z",
            records::tombstone_payload_with(&fixed, "r2", "all", "test", "user"),
        ));
        let start = parse_iso_ms("2026-01-02T10:00:00Z").unwrap();
        let end = parse_iso_ms("2026-01-02T11:00:00Z").unwrap();
        let runs = summary_runs(&events, start, end, 10);
        assert_eq!(runs.len(), 2);
        assert!(search_capture_events(&events, "tokio", 5).is_empty());
        assert!(capture_detail(&events, "r2").is_none());
    }

    #[test]
    fn original_tombstone_hides_only_original_path() {
        use crate::adapters::runtime::FixedClock;
        let mut events = sample_events();
        events.push(event(
            "capture_deleted",
            "2026-01-02T11:00:00Z",
            records::tombstone_payload_with(
                &FixedClock(1_767_302_400_000),
                "r1",
                "original",
                "curated",
                "llm",
            ),
        ));
        let detail = capture_detail(&events, "r1").unwrap();
        assert_eq!(detail["original_deleted"], true);
        assert_eq!(detail["original"]["stored"], false);
        assert!(detail["original"]["path"].is_null());
        assert!(detail["ocr_text"].as_str().unwrap().contains("hello"));
        let search = search_capture_events(&events, "hello", 5);
        assert_eq!(search[0]["original_stored"], false);
        assert!(search[0]["original_path"].is_null());
    }

    #[test]
    fn project_rules_use_priority_and_match_fields() {
        let mut cfg = Config::default();
        cfg.project_tracking.predefined_rules = vec![
            ProjectRule {
                name: "low".into(),
                class_regex: Some("dev\\.zed\\.Zed".into()),
                priority: 1,
                ..Default::default()
            },
            ProjectRule {
                name: "high".into(),
                title_regex: Some("main\\.rs".into()),
                workspace: Some(1),
                priority: 10,
                ..Default::default()
            },
            ProjectRule {
                name: "wrong-workspace".into(),
                class_regex: Some("dev\\.zed\\.Zed".into()),
                workspace: Some(9),
                priority: 99,
                ..Default::default()
            },
        ];
        let events = sample_events();
        let start = parse_iso_ms("2026-01-02T10:00:00Z").unwrap();
        let end = parse_iso_ms("2026-01-02T10:30:00Z").unwrap();
        let found = match_project_rules(&cfg, &events, start, end).unwrap();
        assert_eq!(found.name, "high");
        assert_eq!(found.confidence, 1.0);
        assert_eq!(found.match_count, 1);
        assert_eq!(found.evidence_run_ids, ["r1"]);
        assert!(found.reason.contains("title"));

        cfg.project_tracking.predefined_rules.clear();
        assert!(match_project_rules(&cfg, &events, start, end).is_none());
    }

    #[test]
    fn matching_run_ids_cover_all_matches_past_the_search_cap() {
        let mut events = Vec::new();
        for i in 0..40 {
            let stamp = format!("2026-01-02T10:{i:02}:00Z");
            let run_id = format!("r{i}");
            events.push(event(
                "capture_manifest",
                &stamp,
                manifest(&run_id, &stamp, "dev.zed.Zed", "main.rs", false),
            ));
            events.push(event(
                "ocr_result",
                &stamp,
                json!({"run_id": run_id, "text": "needle text"}),
            ));
        }
        // The chat/MCP search stays bounded...
        assert_eq!(search_capture_events(&events, "needle", 100).len(), 32);
        // ...but the Timeline filter sees every match.
        let ids = matching_capture_run_ids(&events, "needle");
        assert_eq!(ids.len(), 40);
        assert!(ids.contains("r39"));
        assert!(matching_capture_run_ids(&events, "").is_empty());
    }

    #[test]
    fn search_matches_ocr_and_context_bounded() {
        let events = sample_events();
        let results = search_capture_events(&events, "tokio", 5);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["run_id"], "r2");
        assert_eq!(results[0]["original_stored"], true);
        let by_title = search_capture_events(&events, "main", 5);
        assert!(by_title.iter().any(|r| r["run_id"] == "r1"));
        assert!(search_capture_events(&events, "", 5).is_empty());
        assert_eq!(search_capture_events(&events, "tokio", 1).len(), 1);
    }

    #[test]
    fn memory_detects_rabbit_hole_and_context_switching() {
        let mut events = Vec::new();
        let at = parse_iso_ms("2026-01-02T09:00:00Z").unwrap();
        let classes = ["dev.zed.Zed", "firefox", "dev.zed.Zed", "firefox"];
        for i in 0..24usize {
            let stamp = DateTime::<Utc>::from_timestamp_millis(at + i as i64 * 5 * 60_000)
                .unwrap()
                .to_rfc3339();
            let class = classes[i % classes.len()];
            events.push(event(
                "capture_manifest",
                &stamp,
                manifest(
                    &format!("run-{i}"),
                    &stamp,
                    class,
                    if class == "firefox" { "Docs" } else { "lib.rs" },
                    false,
                ),
            ));
        }
        let start = parse_iso_ms("2026-01-02T09:00:00Z").unwrap();
        let end = start + 2 * 3_600_000;
        let (patterns, count) = analyze_memory_patterns(&events, start, end, 0, 10, 0.5);
        assert_eq!(count, 24);
        let kinds: Vec<&str> = patterns.iter().map(|p| p.pattern.as_str()).collect();
        assert!(kinds.contains(&"context_switching"), "{kinds:?}");
        assert!(patterns.iter().all(|p| p.confidence >= 0.5));
        assert!(patterns.iter().all(|p| !p.suggestion.is_empty()));
    }

    #[test]
    fn memory_needs_min_runs_and_late_night_respects_offset() {
        let mut events = Vec::new();
        for i in 0..4 {
            let stamp = format!("2026-01-02T23:0{i}:00Z");
            events.push(event(
                "capture_manifest",
                &stamp,
                manifest(&format!("n{i}"), &stamp, "firefox", "News", false),
            ));
        }
        let start = parse_iso_ms("2026-01-02T22:00:00Z").unwrap();
        let end = parse_iso_ms("2026-01-03T01:00:00Z").unwrap();
        let (none, _) = analyze_memory_patterns(&events, start, end, 0, 10, 0.5);
        assert!(none.is_empty());
        let (patterns, _) = analyze_memory_patterns(&events, start, end, 0, 3, 0.5);
        assert!(patterns.iter().any(|p| p.pattern == "late_night_activity"));
        // Positive offset pushes 23:00 UTC into the next local day (morning).
        let (day, _) = analyze_memory_patterns(&events, start, end, 600, 10, 0.5);
        assert!(!day.iter().any(|p| p.pattern == "late_night_activity"));
    }

    #[test]
    fn projections_bound_and_filter_events() {
        let events = vec![
            event(
                "summary",
                "2026-01-02T11:00:00Z",
                json!({
                    "period": "hourly",
                    "content": {"summary": "Worked on tests"},
                    "curation": {"kept": 1, "deleted": 2},
                    "activity_groups": [{"app": "zed"}]
                }),
            ),
            event(
                "project_inference",
                "2026-01-02T11:00:00Z",
                json!({
                    "name": "HyprRecal", "confidence": 0.9, "threshold": 0.7, "accepted": true
                }),
            ),
            event(
                "memory_insight",
                "2026-01-02T12:00:00Z",
                json!({
                    "patterns": [{"pattern": "rabbit_hole"}], "advisory": true
                }),
            ),
        ];
        let summaries = summary_events(&events, Some("hourly"), 5);
        assert_eq!(summaries[0]["content"], "Worked on tests");
        assert_eq!(summaries[0]["activity_group_count"], 1);
        assert!(summary_events(&events, Some("daily"), 5).is_empty());
        assert_eq!(project_events(&events, 5)[0]["name"], "HyprRecal");
        assert_eq!(
            memory_insight_events(&events, 5)[0]["patterns"][0]["pattern"],
            "rabbit_hole"
        );
    }

    #[test]
    fn project_prompt_context_is_bounded_and_hides_paths() {
        let events = sample_events();
        let start = parse_iso_ms("2026-01-02T10:00:00Z").unwrap();
        let end = parse_iso_ms("2026-01-02T10:30:00Z").unwrap();
        let text = project_prompt_context(&events, start, end, |_| true);
        assert!(text.contains("dev.zed.Zed"));
        assert!(!text.contains("/data/frames"));
        assert!(text.chars().count() <= 6_000);
    }
}
