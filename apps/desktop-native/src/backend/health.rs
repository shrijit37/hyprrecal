use anyhow::Result;
use chrono::{DateTime, Utc};
use hyprrecal_daemon::{config::Config, query::query_logs_tail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const RECENT_WINDOW_SEC: i64 = 2 * 60 * 60;
const EVENT_LIMIT: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthLevel {
    Ok,
    Degraded,
    Error,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentHealth {
    pub id: String,
    pub label: String,
    pub level: HealthLevel,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonHealth {
    pub daemon_running: bool,
    pub pid: Option<i32>,
    pub components: Vec<ComponentHealth>,
    pub checked_at: String,
}

pub fn load_health() -> Result<DaemonHealth> {
    let config_path = Config::default_path();
    let config = if config_path.exists() {
        Config::load(&config_path).unwrap_or_default()
    } else {
        Config::default()
    };
    let pid = daemon_pid();
    let running = pid.is_some();
    // When the daemon is live, its IPC snapshot is the only safe way to read
    // the event tail (it owns the LevelDB lock). Fall back to the on-disk log
    // when the socket is unavailable or the daemon is stopped.
    let events = if running {
        match crate::backend::snapshot::load_snapshot() {
            Ok(snapshot) => snapshot.events,
            Err(_) => disk_events(&config),
        }
    } else {
        disk_events(&config)
    };
    Ok(compute_health(running, pid, &events))
}

fn daemon_pid() -> Option<i32> {
    let raw = std::fs::read_to_string(Config::data_dir().join("daemon.pid")).ok()?;
    let pid: i32 = raw.trim().parse().ok()?;
    if pid <= 0 {
        return None;
    }
    (unsafe { libc::kill(pid, 0) } == 0).then_some(pid)
}

fn disk_events(config: &Config) -> Vec<Value> {
    let path = config
        .daemon
        .db_path
        .clone()
        .unwrap_or_else(|| Config::data_dir().join("leveldb"));
    if !path.join("CURRENT").exists() {
        return Vec::new();
    }
    query_logs_tail(&path, None, EVENT_LIMIT).unwrap_or_default()
}

fn event_kind(event: &Value) -> &str {
    event
        .get("event_type")
        .or_else(|| event.get("eventType"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn compute_health(running: bool, pid: Option<i32>, events: &[Value]) -> DaemonHealth {
    let checked_at = Utc::now().to_rfc3339();
    let mut components = Vec::new();
    if !running {
        components.push(ComponentHealth {
            id: "daemon".into(),
            label: "Daemon process".into(),
            level: HealthLevel::Error,
            detail: Some("Daemon is not running".into()),
        });
        for (id, label) in [
            ("capture", "Capture"),
            ("focus", "Focus inference"),
            ("ocr", "OCR"),
            ("embedding", "Embeddings"),
            ("database", "Database"),
            ("work_queue", "Work queue"),
        ] {
            components.push(ComponentHealth {
                id: id.into(),
                label: label.into(),
                level: HealthLevel::Unknown,
                detail: Some("Daemon is not running".into()),
            });
        }
        return DaemonHealth {
            daemon_running: false,
            pid,
            components,
            checked_at,
        };
    }
    components.push(ComponentHealth {
        id: "daemon".into(),
        label: "Daemon process".into(),
        level: HealthLevel::Ok,
        detail: pid.map(|p| format!("pid {p}")),
    });

    let now = Utc::now().timestamp_millis();
    let window_ms = RECENT_WINDOW_SEC * 1000;
    let recent: Vec<&Value> = events
        .iter()
        .filter(|e| {
            e.get("timestamp")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .is_some_and(|dt| {
                    let age = now - dt.timestamp_millis();
                    age >= 0 && age <= window_ms
                })
        })
        .collect();
    let has = |k: &str| recent.iter().any(|e| event_kind(e) == k);
    let count = |k: &str| recent.iter().filter(|e| event_kind(e) == k).count();

    let capture_ok = recent.iter().any(|e| {
        event_kind(e) == "capture_run"
            && e.get("payload")
                .and_then(|p| p.get("status"))
                .and_then(Value::as_str)
                == Some("changed")
    });
    components.push(if capture_ok {
        ComponentHealth {
            id: "capture".into(),
            label: "Capture".into(),
            level: HealthLevel::Ok,
            detail: None,
        }
    } else if has("daemon_error") {
        ComponentHealth {
            id: "capture".into(),
            label: "Capture".into(),
            level: HealthLevel::Error,
            detail: Some("Recent daemon errors".into()),
        }
    } else {
        ComponentHealth {
            id: "capture".into(),
            label: "Capture".into(),
            level: HealthLevel::Unknown,
            detail: Some("No recent capture runs".into()),
        }
    });

    let focus_unavail = count("focus_unavailable");
    let focus_obs = count("focus_observation");
    components.push(if focus_obs > 0 && focus_unavail == 0 {
        ComponentHealth {
            id: "focus".into(),
            label: "Focus inference".into(),
            level: HealthLevel::Ok,
            detail: None,
        }
    } else if focus_unavail > 0 {
        ComponentHealth {
            id: "focus".into(),
            label: "Focus inference".into(),
            level: HealthLevel::Degraded,
            detail: Some("Focus unavailable recently".into()),
        }
    } else {
        ComponentHealth {
            id: "focus".into(),
            label: "Focus inference".into(),
            level: HealthLevel::Unknown,
            detail: Some("No recent focus observations".into()),
        }
    });

    components.push(simple_signal(
        &recent,
        "ocr",
        "OCR",
        "ocr_result",
        "ocr_error",
    ));
    components.push(simple_signal(
        &recent,
        "embedding",
        "Embeddings",
        "embedding",
        "embedding_error",
    ));
    components.push(simple_signal(
        &recent,
        "database",
        "Database",
        "postgres_write",
        "postgres_error",
    ));
    let dropped = count("work_dropped");
    components.push(if dropped > 0 {
        ComponentHealth {
            id: "work_queue".into(),
            label: "Work queue".into(),
            level: HealthLevel::Degraded,
            detail: Some(format!("{dropped} dropped jobs recently")),
        }
    } else {
        ComponentHealth {
            id: "work_queue".into(),
            label: "Work queue".into(),
            level: HealthLevel::Ok,
            detail: None,
        }
    });

    DaemonHealth {
        daemon_running: running,
        pid,
        components,
        checked_at,
    }
}

fn simple_signal(
    recent: &[&Value],
    id: &str,
    label: &str,
    ok_kind: &str,
    err_kind: &str,
) -> ComponentHealth {
    let err = recent.iter().filter(|e| event_kind(e) == err_kind).count();
    let ok = recent.iter().any(|e| event_kind(e) == ok_kind);
    if err > 0 && !ok {
        ComponentHealth {
            id: id.into(),
            label: label.into(),
            level: HealthLevel::Error,
            detail: Some(format!("Recent {err_kind} events")),
        }
    } else if ok {
        ComponentHealth {
            id: id.into(),
            label: label.into(),
            level: if err > 0 {
                HealthLevel::Degraded
            } else {
                HealthLevel::Ok
            },
            detail: if err > 0 {
                Some("Some recent errors".into())
            } else {
                None
            },
        }
    } else {
        ComponentHealth {
            id: id.into(),
            label: label.into(),
            level: HealthLevel::Unknown,
            detail: Some("No recent data".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn running_daemon_health_uses_recent_events() {
        let now = Utc::now().to_rfc3339();
        let events = vec![
            json!({
                "event_type": "capture_run",
                "timestamp": now,
                "payload": { "id": "run-1", "status": "changed" },
            }),
            json!({ "event_type": "focus_observation", "timestamp": now }),
            json!({ "event_type": "ocr_result", "timestamp": now }),
            json!({ "event_type": "embedding", "timestamp": now }),
            json!({ "event_type": "postgres_write", "timestamp": now }),
        ];
        let health = compute_health(true, Some(42), &events);
        assert!(health.daemon_running);
        assert_eq!(health.pid, Some(42));
        for component in &health.components {
            assert_ne!(
                component.level,
                HealthLevel::Unknown,
                "{} stayed unknown with recent events",
                component.id
            );
        }
    }
}
