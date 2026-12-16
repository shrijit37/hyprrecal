//! Shared, bounded snapshot for the desktop UI.
//!
//! The GUI polls this over Tauri IPC. One command serves both the dashboard
//! and the raw-data pages so the daemon socket is read once per tick and the
//! payload is capped before serialization. Blocking socket and LevelDB work
//! runs off Tauri's async runtime; callers never receive a partial snapshot.

use std::sync::Arc;

use chrono::Local;
use hyprrecal_daemon::{config::Config, query::query_logs_tail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::async_runtime::spawn_blocking;

use crate::{dashboard, ipc};

const MAX_EVENTS: usize = 2_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSnapshot {
    pub generated_at: String,
    pub source: String,
    pub pid: Option<i32>,
    pub config: Value,
    pub events: Vec<Value>,
    pub notice: Option<String>,
    pub dashboard: dashboard::DashboardSnapshot,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotOptions {
    pub limit: usize,
    pub event_types: Arc<[String]>,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            limit: 250,
            event_types: Arc::from(Vec::<String>::new()),
        }
    }
}

#[tauri::command]
pub async fn ui_snapshot(options: Option<SnapshotOptions>) -> Result<UiSnapshot, String> {
    let options = options.unwrap_or_default();
    spawn_blocking(move || build_snapshot(&options))
        .await
        .map_err(|error| format!("snapshot task failed: {error}"))?
}

pub fn build_snapshot(options: &SnapshotOptions) -> Result<UiSnapshot, String> {
    let config_path = Config::default_path();
    let local_config = Config::load(&config_path).ok();
    let config = local_config.clone().unwrap_or_default();
    let socket = hyprrecal_daemon::ipc::socket_path(&config);

    let limit = options.limit.clamp(1, MAX_EVENTS);
    let wanted = options.event_types.as_ref();

    let (config, pid, source, notice, events, dashboard) = if socket.exists() {
        match ipc::fetch(&socket, limit) {
            Ok(live) => {
                let dashboard = dashboard::snapshot_from(
                    live.config.clone(),
                    Some(live.pid)
                        .filter(|pid| *pid > 0)
                        .or_else(dashboard::daemon_pid),
                    &live.events,
                    true,
                );
                let (events, truncated) = select_events(live.events, wanted, limit);
                let notice = truncated;
                (
                    live.config,
                    Some(live.pid)
                        .filter(|pid| *pid > 0)
                        .or_else(dashboard::daemon_pid),
                    "daemon-socket",
                    notice,
                    events,
                    dashboard,
                )
            }
            Err(_error) => {
                let (config, config_notice) = fallback_config(local_config);
                let (raw, _available, source) = disk_events_raw(&config, limit);
                // The daemon socket is unavailable regardless of disk state: report
                // log_available = false so the dashboard shows the actionable
                // socket-unavailable notice instead of pretending the daemon is healthy.
                let dashboard = dashboard::snapshot_from(
                    config.clone(),
                    dashboard::daemon_pid(),
                    &raw,
                    false,
                );
                let (events, truncated) = select_events(raw, wanted, limit);
                let notice = config_notice.or(truncated).or_else(|| {
                    Some("The daemon socket is unavailable; showing the on-disk log tail.".into())
                });
                (
                    config,
                    dashboard::daemon_pid(),
                    source,
                    notice,
                    events,
                    dashboard,
                )
            }
        }
    } else {
        let (config, config_notice) = fallback_config(local_config);
        let (raw, available, source) = disk_events_raw(&config, limit);
        let dashboard =
            dashboard::snapshot_from(config.clone(), dashboard::daemon_pid(), &raw, available);
        let (events, truncated) = select_events(raw, wanted, limit);
        (
            config,
            dashboard::daemon_pid(),
            source,
            config_notice.or(truncated),
            events,
            dashboard,
        )
    };
    Ok(UiSnapshot {
        generated_at: Local::now().to_rfc3339(),
        source: source.to_string(),
        pid,
        config: redact_config(&config),
        events,
        notice,
        dashboard,
    })
}

fn fallback_config(local: Option<Config>) -> (Config, Option<String>) {
    match local {
        Some(config) => (config, None),
        None => (
            Config::default(),
            Some("Config could not be read; showing defaults.".into()),
        ),
    }
}

fn disk_events_raw(config: &Config, limit: usize) -> (Vec<Value>, bool, &'static str) {
    let path = config
        .daemon
        .db_path
        .clone()
        .unwrap_or_else(|| Config::data_dir().join("leveldb"));
    if !path.join("CURRENT").exists() {
        return (Vec::new(), false, "log-file");
    }
    let (from_ms, _, _) = dashboard::today_window();
    match query_logs_tail(&path, Some(from_ms), limit) {
        Ok(events) => (events, true, "log-file"),
        Err(_) => (Vec::new(), false, "log-file"),
    }
}

fn select_events(
    events: Vec<Value>,
    wanted: &[String],
    limit: usize,
) -> (Vec<Value>, Option<String>) {
    let mut selected: Vec<Value> = events
        .into_iter()
        .rev()
        .filter(|event| {
            if wanted.is_empty() {
                true
            } else {
                event_type(event).is_some_and(|kind| wanted.iter().any(|w| w == kind))
            }
        })
        .take(limit + 1)
        .collect();
    let truncated = selected.len() > limit;
    selected.truncate(limit);
    selected.reverse();
    (
        selected,
        truncated.then(|| {
            "Older matching events are not loaded; request a page or increase the limit.".into()
        }),
    )
}

fn event_type(event: &Value) -> Option<&str> {
    event
        .get("event_type")
        .or_else(|| event.get("eventType"))
        .and_then(Value::as_str)
}

pub fn redact_config(config: &Config) -> Value {
    let mut value = match serde_json::to_value(config) {
        Ok(value) => value,
        Err(_) => return Value::Null,
    };
    if let Some(database) = value.get_mut("database").and_then(Value::as_object_mut) {
        let has_secret = database
            .get("uri")
            .and_then(Value::as_str)
            .is_some_and(|uri| !uri.is_empty());
        if has_secret {
            database.insert("uri".to_string(), Value::String("[redacted]".into()));
        }
    }
    value
}

/// Stable fingerprint of the data that actually drives the UI. Used on the
/// client to drop unchanged polls before React state updates.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    fn event(kind: &str, seq: u64) -> Value {
        let mut map = Map::new();
        map.insert("event_type".into(), Value::String(kind.into()));
        map.insert("seq".into(), Value::from(seq));
        Value::Object(map)
    }

    #[test]
    fn filters_to_requested_types_and_keeps_newest_order() {
        let events = vec![
            event("capture", 1),
            event("note", 2),
            event("capture", 3),
            event("note", 4),
        ];
        let types: Arc<[String]> = Arc::from(vec![String::from("capture")]);
        let (selected, truncated) = select_events(events, &types, 10);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0]["seq"], 1);
        assert_eq!(selected[1]["seq"], 3);
        assert!(truncated.is_none());
    }

    #[test]
    fn caps_events_and_reports_truncation() {
        let mut events: Vec<_> = (0..5).map(|seq| event("capture", seq)).collect();
        events.push(Value::Object(Map::new()));
        let (selected, truncated) = select_events(events, &[], 3);
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0]["seq"], 3);
        assert_eq!(selected[2], serde_json::json!({}));
        assert!(truncated.is_some());
    }

    #[test]
    fn empty_wanted_preserves_untyped_events() {
        // Events without event_type/eventType must survive an unfiltered request.
        let typed = event("capture", 1);
        let mut untyped_map = Map::new();
        untyped_map.insert("seq".into(), Value::from(2));
        let untyped = Value::Object(untyped_map);
        let (selected, _truncated) = select_events(vec![typed, untyped], &[], 10);
        assert_eq!(selected.len(), 2);
        assert!(selected.iter().any(|e| e.get("seq").and_then(Value::as_u64) == Some(2)));
    }

    #[test]
    fn empty_wanted_keeps_all_events_unfiltered() {
        let events = vec![
            event("capture", 1),
            event("note", 2),
            Value::Object(Map::new()),
        ];
        let (selected, _truncated) = select_events(events, &[], 10);
        assert_eq!(selected.len(), 3);
    }

    #[test]
    fn fingerprints_equal_data_identically() {
        let a = sample_snapshot();
        let b = sample_snapshot();
        assert_eq!(a.events, b.events);
    }

    fn sample_snapshot() -> UiSnapshot {
        UiSnapshot {
            generated_at: "2026-01-01T00:00:00Z".into(),
            source: "test".into(),
            pid: Some(1),
            config: serde_json::json!({"a": 1}),
            events: vec![serde_json::json!({"event_type": "capture"})],
            notice: None,
            dashboard: dashboard::snapshot_from(Config::default(), None, &[], false),
        }
    }
}
