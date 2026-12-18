use anyhow::{Context, Result, bail};
use chrono::Local;
use hyprrecal_daemon::{config::Config, query::query_logs_tail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

const MAX_EVENTS: usize = 2_000;
const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_millis(1_500);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSnapshot {
    pub generated_at: String,
    pub source: String,
    pub pid: Option<i32>,
    pub config: Value,
    pub events: Vec<Value>,
    pub notice: Option<String>,
    pub dashboard: Value,
}

#[derive(Debug, Deserialize)]
struct LiveSnapshot {
    pid: i32,
    config: Config,
    events: Vec<Value>,
}

pub fn load_snapshot() -> Result<UiSnapshot> {
    let config_path = Config::default_path();
    let local_config = Config::load(&config_path).ok();
    let config = local_config.clone().unwrap_or_default();
    let socket = hyprrecal_daemon::ipc::socket_path(&config);
    let limit = MAX_EVENTS;

    if socket.exists() {
        match fetch_live(&socket, limit) {
            Ok(live) => {
                let pid = Some(live.pid).filter(|p| *p > 0);
                let dashboard = build_dashboard(&live.config, pid, &live.events, true);
                return Ok(UiSnapshot {
                    generated_at: Local::now().to_rfc3339(),
                    source: "daemon-socket".into(),
                    pid,
                    config: redact_config(&live.config),
                    events: live.events,
                    notice: None,
                    dashboard,
                });
            }
            Err(_) => {
                let pid = daemon_pid();
                let (raw, available, source) = disk_events_raw(&config, limit);
                let dashboard = build_dashboard(&config, pid, &raw, available);
                return Ok(UiSnapshot {
                    generated_at: Local::now().to_rfc3339(),
                    source: source.into(),
                    pid,
                    config: redact_config(&config),
                    events: raw,
                    notice: Some(
                        "The daemon socket is unavailable; showing the on-disk log tail.".into(),
                    ),
                    dashboard,
                });
            }
        }
    }

    let pid = daemon_pid();
    let (raw, available, source) = disk_events_raw(&config, limit);
    let dashboard = build_dashboard(&config, pid, &raw, available);
    Ok(UiSnapshot {
        generated_at: Local::now().to_rfc3339(),
        source: source.into(),
        pid,
        config: redact_config(&config),
        events: raw,
        notice: None,
        dashboard,
    })
}

fn fetch_live(path: &Path, limit: usize) -> Result<LiveSnapshot> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let request = format!(
        "GET /snapshot?limit={limit} HTTP/1.1\r\nHost: hyprrecal\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.take(MAX_RESPONSE_BYTES).read_to_end(&mut raw)?;
    let (head, body) = split_response(&raw)?;
    if !head.starts_with(b"HTTP/1.1 200") {
        bail!("daemon IPC returned an error");
    }
    serde_json::from_slice(body).context("invalid daemon IPC response")
}

fn split_response(raw: &[u8]) -> Result<(&[u8], &[u8])> {
    let marker = b"\r\n\r\n";
    let at = raw
        .windows(marker.len())
        .position(|window| window == marker)
        .context("malformed daemon IPC response")?;
    Ok((&raw[..at], &raw[at + marker.len()..]))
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
    // LevelDB allows one open handle per path; concurrent snapshot loads in
    // the GUI must not race each other for the lock.
    static READ_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = READ_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // A transient lock is normal while the daemon (or a previous query in
    // this process) releases the database; retry briefly before giving up.
    for attempt in 0..6 {
        match query_logs_tail(&path, None, limit) {
            Ok(events) => return (events, true, "log-file"),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(15 * (attempt + 1))),
        }
    }
    (Vec::new(), false, "log-file")
}

fn daemon_pid() -> Option<i32> {
    let raw = std::fs::read_to_string(Config::data_dir().join("daemon.pid")).ok()?;
    let pid: i32 = raw.trim().parse().ok()?;
    if pid <= 0 {
        return None;
    }
    (unsafe { libc::kill(pid, 0) } == 0).then_some(pid)
}

fn redact_config(config: &Config) -> Value {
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
            database.insert("uri".into(), Value::String("[redacted]".into()));
        }
    }
    value
}

fn build_dashboard(
    config: &Config,
    pid: Option<i32>,
    events: &[Value],
    log_available: bool,
) -> Value {
    // Minimal dashboard summary; keeps the GUI functional by falling back to
    // the daemon's local IPC socket or the LevelDB log tail when needed.
    let mut captures = 0usize;
    let mut changed = 0usize;
    let mut idle = 0usize;
    let mut skipped = 0usize;
    let mut focus_unavailable = 0usize;
    let mut ocr_results = 0usize;
    let mut embeddings = 0usize;
    let mut errors = 0usize;
    let mut current_focus: Option<Value> = None;
    for event in events {
        let kind = event
            .get("event_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let payload = event.get("payload");
        match kind {
            "capture_run" => {
                let status = payload
                    .and_then(|p| p.get("status"))
                    .and_then(Value::as_str);
                match status {
                    Some("changed") => {
                        captures += 1;
                        changed += 1;
                    }
                    Some("idle") => {
                        captures += 1;
                        idle += 1;
                    }
                    _ => {}
                }
            }
            "capture_skipped" => skipped += 1,
            "focus_unavailable" => focus_unavailable += 1,
            "ocr_result" => ocr_results += 1,
            "embedding" => embeddings += 1,
            "daemon_error" | "inference_error" | "postgres_error" | "work_dropped" => errors += 1,
            "focus_observation" => {
                let focus = payload
                    .and_then(|p| p.get("focus"))
                    .cloned()
                    .unwrap_or(Value::Null);
                if !focus.is_null() {
                    current_focus = Some(serde_json::json!({
                        "class": focus.get("class").and_then(Value::as_str).unwrap_or(""),
                        "title": focus.get("title").and_then(Value::as_str).unwrap_or(""),
                        "workspace": focus.get("workspace").and_then(Value::as_i64).unwrap_or(0),
                        "monitor": focus.get("monitor").and_then(Value::as_i64).unwrap_or(0),
                        "observedAt": event.get("timestamp").and_then(Value::as_str).unwrap_or(""),
                        "skipped": payload.and_then(|p| p.get("skipped")).and_then(Value::as_bool).unwrap_or(false),
                        "skipReason": payload.and_then(|p| p.get("skip_reason")).and_then(Value::as_str),
                    }));
                }
            }
            _ => {}
        }
    }
    let idle_ratio = if captures == 0 {
        0.0
    } else {
        idle as f64 / captures as f64
    };
    let timeline: Vec<Value> = events.iter().rev().take(12).cloned().collect();
    serde_json::json!({
        "generatedAt": Local::now().to_rfc3339(),
        "daemon": {
            "running": pid.is_some(),
            "pid": pid,
            "captureIntervalSecs": config.capture.interval_secs,
            "captureTimeoutMs": config.capture.timeout_ms,
            "databaseConfigured": config.database.resolved_uri().is_some(),
            "ocrEnabled": config.ocr.enabled,
            "embeddingsEnabled": config.embeddings.enabled,
            "skipRulesEnabled": config.capture.enforce_skip_list,
            "retentionMode": config.privacy.retention_mode,
            "dashboardRefreshSecs": config.gui_settings.dashboard_refresh_secs.max(1),
        },
        "today": {
            "date": Local::now().format("%Y-%m-%d").to_string(),
            "captures": captures, "changed": changed, "idle": idle,
            "idleRatio": idle_ratio, "activeMinutes": 0, "skipped": skipped,
            "focusUnavailable": focus_unavailable, "ocrResults": ocr_results,
            "embeddings": embeddings, "errors": errors,
        },
        "currentFocus": current_focus,
        "timeline": timeline,
        "logAvailable": log_available,
        "notice": if pid.is_some() && !log_available { Some("Daemon socket unavailable; showing log tail.") } else { None },
    })
}
