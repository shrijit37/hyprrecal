//! Read-only dashboard data for the GUI.
//!
//! Reuses the daemon's config schema and log query helpers so the home page and
//! the daemon cannot drift apart. All values are derived from time-backed log
//! records; nothing here writes to the log or to config.
//!
//! When the daemon is running, its log is locked, so the snapshot is fetched
//! from the daemon's read-only Unix-socket endpoint. When it is stopped, the
//! log is read directly. Missing or locked data always degrades to an explicit
//! notice instead of fabricated numbers.

use chrono::{DateTime, Local, NaiveDate, TimeZone};
use hyprrecal_daemon::config::Config;

use serde::Serialize;
use serde_json::Value;

const TIMELINE_LIMIT: usize = 12;
const DETAIL_CHARS: usize = 80;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodayMetrics {
    pub date: String,
    pub captures: usize,
    pub changed: usize,
    pub idle: usize,
    pub idle_ratio: f64,
    pub active_minutes: usize,
    pub skipped: usize,
    pub focus_unavailable: usize,
    pub ocr_results: usize,
    pub embeddings: usize,
    pub errors: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusCard {
    pub class: String,
    pub title: String,
    pub workspace: i64,
    pub monitor: i64,
    pub observed_at: String,
    pub skipped: bool,
    pub skip_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineEntry {
    pub at: String,
    pub kind: String,
    pub title: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSnapshot {
    pub generated_at: String,
    pub daemon: DaemonStatus,
    pub today: TodayMetrics,
    pub current_focus: Option<FocusCard>,
    pub timeline: Vec<TimelineEntry>,
    pub log_available: bool,
    pub notice: Option<String>,
}

/// The GUI's single read path for the home page. Never fabricates data: when
/// the log is missing, locked or unreadable it returns empty metrics plus a
/// notice that explains why.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: Option<i32>,
    pub capture_interval_secs: u64,
    pub capture_timeout_ms: u64,
    pub database_configured: bool,
    pub ocr_enabled: bool,
    pub embeddings_enabled: bool,
    pub skip_rules_enabled: bool,
    pub retention_mode: String,
    pub dashboard_refresh_secs: u64,
}

/// Derive a dashboard snapshot from an already-fetched event slice. The shared
/// UI command calls this so the daemon socket is read only once per poll.
pub fn snapshot_from(
    config: Config,
    pid: Option<i32>,
    events: &[Value],
    log_available: bool,
) -> DashboardSnapshot {
    let (_, _, local_date) = today_window();
    let today_events: Vec<Value> = events
        .iter()
        .filter(|event| is_today(event, &local_date))
        .cloned()
        .collect();
    let Some(events) = (!today_events.is_empty()).then_some(today_events.as_slice()) else {
        return DashboardSnapshot {
            generated_at: Local::now().to_rfc3339(),
            daemon: daemon_status(&config, pid),
            today: TodayMetrics {
                date: local_date.clone(),
                ..TodayMetrics::default()
            },
            current_focus: None,
            timeline: Vec::new(),
            log_available,
            notice: Some(if pid.is_some() && !log_available {
                "The daemon is running but its query socket is unavailable; restart it with scripts/start.sh.".into()
            } else if pid.is_some() {
                "No activity recorded yet. The daemon is running.".into()
            } else if log_available {
                "No activity recorded for today yet.".into()
            } else {
                "No recorded data yet — start the daemon to begin capturing.".into()
            }),
        };
    };
    let today = aggregate(events, &local_date);
    let current_focus = current_focus(events);
    let timeline = timeline(events);
    let notice = (today.captures == 0 && timeline.is_empty())
        .then(|| "No activity recorded for today yet.".into());
    DashboardSnapshot {
        generated_at: Local::now().to_rfc3339(),
        daemon: daemon_status(&config, pid),
        today,
        current_focus,
        timeline,
        log_available,
        notice,
    }
}

fn daemon_status(config: &Config, pid: Option<i32>) -> DaemonStatus {
    DaemonStatus {
        running: pid.is_some(),
        pid,
        capture_interval_secs: config.capture.interval_secs,
        capture_timeout_ms: config.capture.timeout_ms,
        database_configured: config.database.resolved_uri().is_some(),
        ocr_enabled: config.ocr.enabled,
        embeddings_enabled: config.embeddings.enabled,
        skip_rules_enabled: config.capture.enforce_skip_list
            && (config.privacy.use_builtin_skip_rules
                || !config.privacy.extra_skip_rules.is_empty()),
        retention_mode: config.privacy.retention_mode.clone(),
        dashboard_refresh_secs: config.gui_settings.dashboard_refresh_secs.max(1),
    }
}
// A pid file alone is not proof the daemon lives; signal 0 checks liveness
/// without delivering a signal.
pub fn daemon_pid() -> Option<i32> {
    let raw = std::fs::read_to_string(Config::data_dir().join("daemon.pid")).ok()?;
    let pid: i32 = raw.trim().parse().ok()?;
    if pid <= 0 {
        return None;
    }
    // SAFETY: signal 0 performs existence/permission checks only.
    (unsafe { libc::kill(pid, 0) } == 0).then_some(pid)
}

/// UTC milliseconds for the start of a local calendar day. Midnight does not
/// exist in every timezone on every DST transition, so try the first few hours
/// instead of assuming a fixed offset. `earliest()` avoids panicking on an
/// ambiguous local time during a fall-back.
fn local_day_start_ms(date: NaiveDate) -> Option<i64> {
    (0..4).find_map(|hour| {
        date.and_hms_opt(hour, 0, 0)
            .and_then(|naive| Local.from_local_datetime(&naive).earliest())
            .map(|dt| dt.timestamp_millis())
    })
}

/// Local calendar day bounds in UTC milliseconds, with one hour of slack on
/// each side. The end uses the *next* local midnight so a 23- or 25-hour DST
/// day is covered entirely; `events_for_today` remains the source of truth.
pub fn today_window() -> (i64, i64, String) {
    let now = Local::now();
    let date: NaiveDate = now.date_naive();
    let next = date.succ_opt().unwrap_or(date);
    let start = local_day_start_ms(date)
        .or_else(|| Some(date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis()))
        .unwrap_or_else(|| now.timestamp_millis());
    let end = local_day_start_ms(next)
        .or_else(|| Some(next.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis()))
        .unwrap_or(start + 86_400_000);
    (
        start - 3_600_000,
        end + 3_600_000,
        date.format("%Y-%m-%d").to_string(),
    )
}

fn event_time(event: &Value) -> Option<DateTime<Local>> {
    event
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Local))
}

fn is_today(event: &Value, date: &str) -> bool {
    event_time(event)
        .map(|dt| dt.format("%Y-%m-%d").to_string() == date)
        .unwrap_or(false)
}

fn str_at<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn aggregate(events: &[Value], date: &str) -> TodayMetrics {
    let mut out = TodayMetrics {
        date: date.to_string(),
        ..TodayMetrics::default()
    };
    let mut changed_minutes = std::collections::HashSet::new();

    for event in events.iter().filter(|e| is_today(e, date)) {
        let payload = event.get("payload");
        match str_at(event, "event_type") {
            "capture_run" => match payload
                .and_then(|p| p.get("status"))
                .and_then(Value::as_str)
            {
                Some("changed") => {
                    out.changed += 1;
                    if let Some(at) = event_time(event) {
                        changed_minutes.insert(at.format("%Y-%m-%dT%H:%M").to_string());
                    }
                }
                Some("idle") => out.idle += 1,
                _ => {}
            },
            "capture_skipped" => out.skipped += 1,
            "focus_unavailable" => out.focus_unavailable += 1,
            "ocr_result" => out.ocr_results += 1,
            "embedding" => out.embeddings += 1,
            "daemon_error" | "inference_error" | "postgres_error" | "work_dropped" => {
                out.errors += 1
            }
            _ => {}
        }
    }

    out.captures = out.changed + out.idle;
    out.active_minutes = changed_minutes.len();
    let total = out.changed + out.idle;
    out.idle_ratio = if total == 0 {
        0.0
    } else {
        out.idle as f64 / total as f64
    };
    out
}

fn current_focus(events: &[Value]) -> Option<FocusCard> {
    events
        .iter()
        .rev()
        .find(|event| str_at(event, "event_type") == "focus_observation")
        .and_then(|event| {
            let payload = event.get("payload")?;
            let focus = payload.get("focus")?;
            let skip = payload
                .get("skips")
                .and_then(Value::as_array)
                .and_then(|skips| {
                    skips
                        .iter()
                        .find(|skip| skip.get("skipped").and_then(Value::as_bool) == Some(true))
                });
            let skip_reason = skip
                .and_then(|s| s.get("reason"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(short_detail)
                .or_else(|| {
                    payload
                        .get("focus_unavailable")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(short_detail)
                });
            Some(FocusCard {
                class: str_at(focus, "class").to_string(),
                title: str_at(focus, "title").to_string(),
                workspace: focus
                    .get("workspace_id")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
                monitor: focus
                    .get("monitor")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
                observed_at: event_time(event)
                    .map(|dt| dt.to_rfc3339())
                    .unwrap_or_else(|| str_at(event, "timestamp").to_string()),
                skipped: skip.is_some() || skip_reason.is_some(),
                skip_reason,
            })
        })
}

fn short_detail(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= DETAIL_CHARS {
        flat
    } else {
        format!("{}…", flat.chars().take(DETAIL_CHARS).collect::<String>())
    }
}

fn timeline(events: &[Value]) -> Vec<TimelineEntry> {
    let mut out = Vec::new();
    for event in events.iter().rev() {
        if out.len() >= TIMELINE_LIMIT {
            break;
        }
        let at = event_time(event)
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_else(|| str_at(event, "timestamp").to_string());
        let payload = event.get("payload");
        let entry = match str_at(event, "event_type") {
            "focus_observation" => {
                let focus = payload.and_then(|p| p.get("focus"));
                let title = focus
                    .and_then(|f| f.get("title"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| focus.and_then(|f| f.get("class")).and_then(Value::as_str))
                    .unwrap_or("Unknown window");
                let detail = focus
                    .and_then(|f| f.get("workspace_name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(short_detail);
                Some(("focus", short_detail(title), detail))
            }
            "capture_run" => match payload
                .and_then(|p| p.get("status"))
                .and_then(Value::as_str)
            {
                Some("changed") => Some(("change", "Screen changed".to_string(), None)),
                Some("idle") => Some(("idle", "Idle frame".to_string(), None)),
                _ => None,
            },
            "capture_skipped" => {
                let reason = payload
                    .and_then(|p| p.get("reason"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        payload
                            .and_then(|p| p.get("skips"))
                            .and_then(Value::as_array)
                            .and_then(|skips| skips.first())
                            .and_then(|s| s.get("reason"))
                            .and_then(Value::as_str)
                    });
                Some((
                    "skipped",
                    "Window skipped".to_string(),
                    reason.filter(|s| !s.is_empty()).map(short_detail),
                ))
            }
            "focus_unavailable" => Some((
                "skipped",
                "Focus unavailable".to_string(),
                payload
                    .and_then(|p| p.get("reason"))
                    .and_then(Value::as_str)
                    .map(short_detail),
            )),
            "ocr_result" => Some((
                "ocr",
                "Text extracted".to_string(),
                payload
                    .and_then(|p| p.get("language"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
            )),
            "daemon_start" => Some(("system", "Daemon started".to_string(), None)),
            "daemon_stop" => Some(("system", "Daemon stopped".to_string(), None)),
            "daemon_error" | "inference_error" | "postgres_error" | "work_dropped" => {
                Some(("error", "Background job error".to_string(), None))
            }
            _ => None,
        };
        if let Some((kind, title, detail)) = entry {
            out.push(TimelineEntry {
                at,
                kind: kind.to_string(),
                title,
                detail,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use serde_json::json;

    fn envelope(kind: &str, at: DateTime<Local>, payload: Value) -> Value {
        json!({
            "timestamp": at.to_rfc3339(),
            "event_type": kind,
            "payload": payload,
        })
    }

    #[test]
    fn snapshot_from_filters_old_focus_and_timeline_events() {
        let now = Local::now();
        let date = now.date_naive();
        let today = envelope(
            "focus_observation",
            now,
            json!({"focus": {"class": "today", "title": "Today", "workspace_id": 1, "monitor": 0}, "skips": []}),
        );
        let yesterday = envelope(
            "focus_observation",
            date.and_hms_opt(12, 0, 0)
                .unwrap()
                .and_local_timezone(Local)
                .unwrap()
                - Duration::days(1),
            json!({"focus": {"class": "old", "title": "Yesterday", "workspace_id": 1, "monitor": 0}, "skips": []}),
        );
        let old_capture = envelope(
            "capture_run",
            date.and_hms_opt(12, 0, 0)
                .unwrap()
                .and_local_timezone(Local)
                .unwrap()
                - Duration::days(1),
            json!({"status": "changed"}),
        );
        let snapshot = snapshot_from(
            Config::default(),
            None,
            &[old_capture, yesterday, today],
            true,
        );
        assert_eq!(snapshot.current_focus.expect("today focus").class, "today");
        assert!(snapshot.timeline.iter().all(|entry| entry.kind != "change"));
    }

    #[test]
    fn aggregates_today_from_capture_runs() {
        let now = Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let events = vec![
            envelope(
                "focus_observation",
                now,
                json!({"focus": {"class": "code", "title": "main.rs"}, "skips": []}),
            ),
            envelope("capture_run", now, json!({"status": "changed"})),
            envelope(
                "capture_run",
                now - Duration::minutes(2),
                json!({"status": "changed"}),
            ),
            envelope("capture_run", now, json!({"status": "idle"})),
            envelope("capture_skipped", now, json!({"reason": "private window"})),
            envelope("ocr_result", now, json!({"language": "eng"})),
            envelope(
                "focus_unavailable",
                now,
                json!({"reason": "is Hyprland running?"}),
            ),
        ];

        let metrics = aggregate(&events, &date);
        assert_eq!(metrics.captures, 3);
        assert_eq!(metrics.changed, 2);
        assert_eq!(metrics.idle, 1);
        assert_eq!(metrics.skipped, 1);
        assert_eq!(metrics.ocr_results, 1);
        assert_eq!(metrics.active_minutes, 2);
        assert!((metrics.idle_ratio - 1.0 / 3.0).abs() < 1e-9);
        // The ordinary focus_observation above must not inflate this count;
        // only the dedicated focus_unavailable event does.
        assert_eq!(metrics.focus_unavailable, 1);
    }

    #[test]
    fn today_window_covers_local_day_and_now() {
        let now = Local::now();
        let (from, to, date) = today_window();
        assert!(from < now.timestamp_millis());
        assert!(now.timestamp_millis() < to);
        assert_eq!(date, now.format("%Y-%m-%d").to_string());
        // Slack plus at least one local day, including 23/25-hour DST days.
        assert!(to - from >= 86_400_000);
    }

    #[test]
    fn empty_log_yields_zero_metrics() {
        let metrics = aggregate(&[], &Local::now().format("%Y-%m-%d").to_string());
        assert_eq!(metrics.captures, 0);
        assert_eq!(metrics.idle_ratio, 0.0);
    }

    #[test]
    fn focus_is_latest_observation_with_skip_reason() {
        let now = Local::now();
        let events = vec![
            envelope(
                "focus_observation",
                now - Duration::minutes(1),
                json!({"focus": {"class": "old", "title": "Old", "workspace_id": 1, "monitor": 0}, "skips": []}),
            ),
            envelope(
                "focus_observation",
                now,
                json!({
                    "focus": {"class": "new", "title": "New", "workspace_id": 2, "monitor": 1},
                    "skips": [{"skipped": true, "reason": "incognito window"}],
                }),
            ),
        ];

        let focus = current_focus(&events).expect("an observation exists");
        assert_eq!(focus.class, "new");
        assert_eq!(focus.title, "New");
        assert_eq!(focus.workspace, 2);
        assert!(focus.skipped);
        assert_eq!(focus.skip_reason.as_deref(), Some("incognito window"));
    }

    #[test]
    fn snapshot_from_empty_today_sets_date_and_notice_branches() {
        let today = Local::now().format("%Y-%m-%d").to_string();

        // pid known, log unavailable → socket-unavailable notice
        let s = snapshot_from(Config::default(), Some(1234), &[], false);
        assert_eq!(s.today.date, today);
        assert!(!s.log_available);
        assert_eq!(
            s.notice.as_deref(),
            Some("The daemon is running but its query socket is unavailable; restart it with scripts/start.sh.")
        );

        // pid known, log available → running daemon notice
        let s = snapshot_from(Config::default(), Some(1234), &[], true);
        assert_eq!(s.today.date, today);
        assert_eq!(
            s.notice.as_deref(),
            Some("No activity recorded yet. The daemon is running.")
        );

        // pid unknown, log available → no activity for today
        let s = snapshot_from(Config::default(), None, &[], true);
        assert_eq!(s.today.date, today);
        assert_eq!(
            s.notice.as_deref(),
            Some("No activity recorded for today yet.")
        );

        // pid unknown, log unavailable → start daemon
        let s = snapshot_from(Config::default(), None, &[], false);
        assert_eq!(s.today.date, today);
        assert_eq!(
            s.notice.as_deref(),
            Some("No recorded data yet — start the daemon to begin capturing.")
        );
    }
}
