//! Realtime daemon health for the sidebar status card.
//!
//! Every check is derived from observable signals: the pid file plus
//! signal-0 liveness, and the tail of the event log (capture runs, focus
//! observations, OCR results, embeddings, errors). Configuration flags alone
//! are never reported as "working": a configured but silent OCR endpoint
//! reads as "no recent data", not healthy. Nothing here writes to the log or
//! to config.

use chrono::{DateTime, Utc};
use hyprrecal_daemon::config::Config;
use hyprrecal_daemon::ipc::socket_path;
use serde::Serialize;
use serde_json::Value;
use tauri::async_runtime::spawn_blocking;

use crate::{dashboard, ipc as gui_ipc};

/// How far back a signal must have been seen to count as "recent".
const RECENT_WINDOW_SEC: i64 = 2 * 60 * 60; // 2 hours
/// How many tail events to inspect.
const EVENT_LIMIT: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthLevel {
    Ok,
    Degraded,
    Error,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentHealth {
    pub id: String,
    pub label: String,
    pub level: HealthLevel,
    pub detail: Option<String>,
    pub checked_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthSummary {
    pub ok: usize,
    pub degraded: usize,
    pub error: usize,
    pub unknown: usize,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonHealth {
    pub daemon_running: bool,
    pub pid: Option<i32>,
    pub components: Vec<ComponentHealth>,
    pub summary: HealthSummary,
    pub checked_at: String,
}

#[tauri::command]
pub async fn daemon_health() -> Result<DaemonHealth, String> {
    let config_path = Config::default_path();
    // A missing config means defaults; an unreadable one is an error, not a
    // silent fallback that could report a false stopped/unconfigured state.
    let config = if config_path.exists() {
        Config::load(&config_path).map_err(|error| format!("reading config: {error}"))?
    } else {
        Config::default()
    };
    let socket = socket_path(&config);

    let (pid, ipc_events, ipc_config) = if socket.exists() {
        match spawn_blocking(move || gui_ipc::fetch(&socket, EVENT_LIMIT)).await {
            Ok(Ok(snapshot)) => (
                Some(snapshot.pid),
                Some(snapshot.events),
                Some(snapshot.config),
            ),
            // The running daemon holds the LevelDB lock, so a failed IPC read
            // cannot be replaced by a direct log read. Keep the live pid and
            // report components as unreported rather than erroring the command.
            Ok(Err(_)) | Err(_) => (dashboard::daemon_pid(), Some(Vec::new()), None),
        }
    } else {
        (dashboard::daemon_pid(), None, None)
    };
    let running = pid.is_some();
    let config = ipc_config.unwrap_or(config);
    // A stopped daemon is reported from the pid alone. Never let an unreadable
    // log hide that state behind a command error.
    // The running daemon holds the LevelDB lock; only the IPC snapshot can
    // supply events. Without it, components stay unreported rather than
    // reading a locked log or fabricating health.
    let events = ipc_events.unwrap_or_default();

    Ok(health_check(&config, running, pid, &events))
}

fn event_kind(event: &Value) -> &str {
    event
        .get("event_type")
        .or_else(|| event.get("eventType"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// A changed capture is real capture work; an idle run is a no-op.
fn changed_capture(event: &Value) -> bool {
    event_kind(event) == "capture_run"
        && event
            .get("payload")
            .and_then(|p| p.get("status"))
            .and_then(Value::as_str)
            == Some("changed")
}

/// Newest timestamp among events of a kind, for comparing success against error.
fn latest_at(events: &[&Value], kind: &str) -> Option<i64> {
    events
        .iter()
        .filter(|event| event_kind(event) == kind)
        .filter_map(|event| {
            event
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        })
        .map(|dt| dt.timestamp_millis())
        .max()
}

fn health_check(
    config: &Config,
    running: bool,
    pid: Option<i32>,
    events: &[Value],
) -> DaemonHealth {
    let checked_at = Utc::now().to_rfc3339();

    if !running {
        let down = |id: &'static str, label: &str| component(
            id,
            label,
            HealthLevel::Unknown,
            Some("Daemon is not running".into()),
        );
        return DaemonHealth {
            daemon_running: false,
            pid,
            components: vec![
                component("daemon", "Daemon process", HealthLevel::Error, None),
                down("capture", "Capture"),
                down("focus", "Focus inference"),
                down("ocr", "OCR"),
                down("embedding", "Embeddings"),
                down("database", "Database (PostgreSQL)"),
                down("work_queue", "Work queue"),
            ],
            summary: summary(&[
                HealthLevel::Error,
                HealthLevel::Unknown,
                HealthLevel::Unknown,
                HealthLevel::Unknown,
                HealthLevel::Unknown,
                HealthLevel::Unknown,
                HealthLevel::Unknown,
            ]),
            checked_at,
        };
    }

    let window_ms = RECENT_WINDOW_SEC * 1_000;
    let recent = |event: &Value| -> bool {
        event
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|dt| {
                let age_ms = Utc::now().timestamp_millis() - dt.timestamp_millis();
                // A future-dated event is not evidence of recent health.
                age_ms >= 0 && age_ms <= window_ms
            })
    };

    let recent_events: Vec<&Value> = events.iter().filter(|e| recent(e)).collect();
    // Borrow the event's own string instead of allocating on every comparison.

    let capture_runs = recent_events.iter().filter(|e| changed_capture(e)).count();
    let focus_unavailable = recent_events
        .iter()
        .filter(|e| event_kind(e) == "focus_unavailable")
        .count();
    let focus_observations = recent_events
        .iter()
        .filter(|e| event_kind(e) == "focus_observation")
        .count();
    let ocr_results = recent_events.iter().filter(|e| event_kind(e) == "ocr_result").count();
    let embeddings = recent_events.iter().filter(|e| event_kind(e) == "embedding").count();
    let inference_errors = recent_events
        .iter()
        .filter(|e| event_kind(e) == "inference_error")
        .count();
    let postgres_errors = recent_events
        .iter()
        .filter(|e| event_kind(e) == "postgres_error")
        .count();
    let work_dropped = recent_events.iter().filter(|e| event_kind(e) == "work_dropped").count();
    let daemon_errors = recent_events
        .iter()
        .filter(|e| event_kind(e) == "daemon_error")
        .count();

    let capture = if daemon_errors > 0 {
        // The daemon logs failures as generic `daemon_error` events. They are
        // real errors, so capture cannot be reported healthy even when a
        // capture run succeeded in the same window.
        component(
            "capture",
            "Capture",
            HealthLevel::Error,
            Some("Daemon errors recorded; capture status unverified".into()),
        )
    } else if capture_runs > 0 {
        component("capture", "Capture", HealthLevel::Ok, None)
    } else {
        component(
            "capture",
            "Capture",
            HealthLevel::Unknown,
            Some("No capture runs yet".into()),
        )
    };

    let focus = if focus_unavailable > 0 {
        component(
            "focus",
            "Focus inference",
            HealthLevel::Degraded,
            Some("Focus unavailable in the recent window".into()),
        )
    } else if focus_observations > 0 {
        component("focus", "Focus inference", HealthLevel::Ok, None)
    } else {
        component(
            "focus",
            "Focus inference",
            HealthLevel::Unknown,
            Some("No focus observations yet".into()),
        )
    };

    // A success in the same window must not hide a more recent error.
    let inference_error_at = latest_at(&recent_events, "inference_error");
    let failing_after = |success_kind: &str| {
        inference_error_at.is_some_and(|error_at| {
            latest_at(&recent_events, success_kind).map_or(true, |ok_at| error_at > ok_at)
        })
    };
    let ocr_failing = failing_after("ocr_result");
    let embedding_failing = failing_after("embedding");

    let ocr = if ocr_failing {
        component(
            "ocr",
            "OCR",
            HealthLevel::Degraded,
            Some("Inference errors recorded; OCR may be failing".into()),
        )
    } else if ocr_results > 0 {
        component("ocr", "OCR", HealthLevel::Ok, None)
    } else if inference_errors > 0 {
        component(
            "ocr",
            "OCR",
            HealthLevel::Degraded,
            Some("Inference errors recorded; OCR may be failing".into()),
        )
    } else if capture_runs > 0 {
        component(
            "ocr",
            "OCR",
            HealthLevel::Unknown,
            Some("No OCR output yet".into()),
        )
    } else {
        component(
            "ocr",
            "OCR",
            HealthLevel::Unknown,
            Some("No capture work yet".into()),
        )
    };

    let embedding = if embedding_failing {
        component(
            "embedding",
            "Embeddings",
            HealthLevel::Degraded,
            Some("Inference errors recorded; embeddings may be failing".into()),
        )
    } else if embeddings > 0 {
        component("embedding", "Embeddings", HealthLevel::Ok, None)
    } else if inference_errors > 0 {
        component(
            "embedding",
            "Embeddings",
            HealthLevel::Degraded,
            Some("Inference errors recorded; embeddings may be failing".into()),
        )
    } else if ocr_results > 0 {
        component(
            "embedding",
            "Embeddings",
            HealthLevel::Unknown,
            Some("No embedding output yet".into()),
        )
    } else {
        component(
            "embedding",
            "Embeddings",
            HealthLevel::Unknown,
            Some("No OCR text yet".into()),
        )
    };

    let database = if !config.database.resolved_uri().is_some() {
        component(
            "database",
            "Database (PostgreSQL)",
            HealthLevel::Unknown,
            Some("Database not configured".into()),
        )
    } else if postgres_errors > 0 {
        component(
            "database",
            "Database (PostgreSQL)",
            HealthLevel::Degraded,
            Some("Postgres sink errors; records kept locally".into()),
        )
    } else if capture_runs > 0 {
        // A recent capture run with no recorded sink error is observable
        // evidence that the configured sink is working. Configuration alone
        // is not: a configured but silent database must stay unreported.
        component("database", "Database (PostgreSQL)", HealthLevel::Ok, None)
    } else {
        component(
            "database",
            "Database (PostgreSQL)",
            HealthLevel::Unknown,
            Some("No database writes observed yet".into()),
        )
    };

    let work_queue = if work_dropped > 0 {
        component(
            "work_queue",
            "Work queue",
            HealthLevel::Degraded,
            Some("Capture work dropped: downstream queue full".into()),
        )
    } else {
        // Neither a capture run nor the absence of drops proves the queue is
        // healthy; there is no queue success signal to read.
        component(
            "work_queue",
            "Work queue",
            HealthLevel::Unknown,
            Some("No work queue observations".into()),
        )
    };

    let levels = [
        HealthLevel::Ok, // daemon itself: running = ok
        capture.level,
        focus.level,
        ocr.level,
        embedding.level,
        database.level,
        work_queue.level,
    ];
    let summary = summary(&levels);

    DaemonHealth {
        daemon_running: true,
        pid,
        components: vec![
            component("daemon", "Daemon process", HealthLevel::Ok, None),
            capture,
            focus,
            ocr,
            embedding,
            database,
            work_queue,
        ],
        summary,
        checked_at,
    }
}

fn component(id: &'static str, label: &str, level: HealthLevel, detail: Option<String>) -> ComponentHealth {
    ComponentHealth {
        id: id.to_string(),
        label: label.to_string(),
        level,
        detail,
        checked_at: Utc::now().to_rfc3339(),
    }
}

fn summary(levels: &[HealthLevel]) -> HealthSummary {
    let mut ok = 0;
    let mut degraded = 0;
    let mut error = 0;
    let mut unknown = 0;
    for level in levels {
        match level {
            HealthLevel::Ok => ok += 1,
            HealthLevel::Degraded => degraded += 1,
            HealthLevel::Error => error += 1,
            HealthLevel::Unknown => unknown += 1,
        }
    }
    let label = if error > 0 {
        format!("{} error{}", error, if error == 1 { "" } else { "s" })
    } else if degraded > 0 {
        format!("{} warning{}", degraded, if degraded == 1 { "" } else { "s" })
    } else if ok == levels.len() {
        "All okay".to_string()
    } else {
        "Some components unreported".to_string()
    };
    HealthSummary {
        ok,
        degraded,
        error,
        unknown,
        label,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(kind: &str, offset_secs: i64) -> Value {
        let stamp = (Utc::now() - chrono::Duration::seconds(offset_secs)).to_rfc3339();
        if kind == "capture_run" {
            json!({"timestamp": stamp, "event_type": kind, "payload": {"status": "changed"}})
        } else {
            json!({"timestamp": stamp, "event_type": kind})
        }
    }

    #[test]
    fn stopped_daemon_is_error_and_components_unknown() {
        let mut config = Config::default();
        // A configured database cannot be verified while the daemon is stopped.
        config.database.uri = "postgres://localhost/hyprrecal".into();
        let health = health_check(&config, false, None, &[]);
        assert!(!health.daemon_running);
        assert_eq!(health.summary.error, 1);
        assert_eq!(health.summary.unknown, 6);
        assert_eq!(health.summary.label, "1 error");
        assert_eq!(health.components[0].id, "daemon");
        assert_eq!(health.components[0].level, HealthLevel::Error);
        for component in &health.components[1..] {
            assert_eq!(component.level, HealthLevel::Unknown);
        }
    }

    #[test]
    fn healthy_running_daemon_reports_all_okay() {
        let mut config = Config::default();
        config.database.uri = "postgres://localhost/hyprrecal_test".into();
        let events = vec![
            event("capture_run", 30),
            event("focus_observation", 30),
            event("ocr_result", 30),
            event("embedding", 30),
        ];
        let health = health_check(&config, true, Some(1), &events);
        assert_eq!(health.summary.label, "Some components unreported");
        assert_eq!(health.summary.error, 0);
        assert_eq!(health.components.iter().filter(|c| c.level == HealthLevel::Ok).count(), 6);
        assert_eq!(
            health.components.iter().find(|c| c.id == "work_queue").map(|c| c.level),
            Some(HealthLevel::Unknown)
        );
    }

    #[test]
    fn inference_error_degrades_ocr_and_embedding() {
        let events = vec![
            event("capture_run", 30),
            event("focus_observation", 30),
            event("inference_error", 30),
        ];
        let health = health_check(&Config::default(), true, Some(1), &events);
        let level = |id: &str| {
            health
                .components
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.level)
                .unwrap()
        };
        assert_eq!(level("ocr"), HealthLevel::Degraded);
        assert_eq!(level("embedding"), HealthLevel::Degraded);
        assert_eq!(health.summary.label, "2 warnings");
    }

    #[test]
    fn recent_inference_error_is_not_masked_by_an_older_success() {
        let events = vec![
            event("capture_run", 200),
            event("ocr_result", 120),
            event("embedding", 120),
            event("inference_error", 30),
        ];
        let health = health_check(&Config::default(), true, Some(1), &events);
        let level = |id: &str| {
            health.components.iter().find(|c| c.id == id).map(|c| c.level).unwrap()
        };
        assert_eq!(level("ocr"), HealthLevel::Degraded);
        assert_eq!(level("embedding"), HealthLevel::Degraded);
    }

    #[test]
    fn newer_success_clears_an_older_inference_error() {
        let events = vec![
            event("capture_run", 200),
            event("inference_error", 120),
            event("ocr_result", 30),
            event("embedding", 30),
        ];
        let health = health_check(&Config::default(), true, Some(1), &events);
        let level = |id: &str| {
            health.components.iter().find(|c| c.id == id).map(|c| c.level).unwrap()
        };
        assert_eq!(level("ocr"), HealthLevel::Ok);
        assert_eq!(level("embedding"), HealthLevel::Ok);
    }

    #[test]
    fn idle_captures_are_not_successful_captures() {
        let stamp = (Utc::now() - chrono::Duration::seconds(30)).to_rfc3339();
        let events = vec![json!({
            "timestamp": stamp,
            "event_type": "capture_run",
            "payload": {"status": "idle"}
        })];
        let health = health_check(&Config::default(), true, Some(1), &events);
        assert_eq!(
            health.components.iter().find(|c| c.id == "capture").map(|c| c.level),
            Some(HealthLevel::Unknown)
        );
    }

    #[test]
    fn stale_events_do_not_count() {
        // An event older than the two-hour window is stale.
        let events = vec![event("capture_run", RECENT_WINDOW_SEC + 60)];
        let health = health_check(&Config::default(), true, Some(1), &events);
        assert_eq!(
            health.components.iter().find(|c| c.id == "capture").map(|c| c.level),
            Some(HealthLevel::Unknown)
        );
    }

    #[test]
    fn future_dated_events_do_not_count() {
        let stamp = (Utc::now() + chrono::Duration::seconds(600)).to_rfc3339();
        let events = vec![json!({"timestamp": stamp, "event_type": "capture_run"})];
        let health = health_check(&Config::default(), true, Some(1), &events);
        assert_eq!(
            health.components.iter().find(|c| c.id == "capture").map(|c| c.level),
            Some(HealthLevel::Unknown)
        );
    }

    #[test]
    fn configured_database_without_writes_is_not_reported_ok() {
        let mut config = Config::default();
        config.database.uri = "postgres://localhost/hyprrecal".into();
        let health = health_check(&config, true, Some(1), &[]);
        assert_eq!(
            health.components.iter().find(|c| c.id == "database").map(|c| c.level),
            Some(HealthLevel::Unknown)
        );
    }

    #[test]
    fn daemon_error_is_not_hidden_by_a_successful_capture() {
        let events = vec![event("capture_run", 30), event("daemon_error", 30)];
        let health = health_check(&Config::default(), true, Some(1), &events);
        assert_eq!(
            health.components.iter().find(|c| c.id == "capture").map(|c| c.level),
            Some(HealthLevel::Error)
        );
    }

    #[test]
    fn work_queue_without_observations_is_not_reported_ok() {
        let health = health_check(&Config::default(), true, Some(1), &[]);
        assert_eq!(
            health.components.iter().find(|c| c.id == "work_queue").map(|c| c.level),
            Some(HealthLevel::Unknown)
        );
    }
}
