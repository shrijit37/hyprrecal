use crate::adapters::query::query_snapshot_state;
use crate::daemon::{
    activity::{self, ActivityTracker, ActivityWindow},
    config::Config,
};
use anyhow::{Context, Result, bail};
use chrono::{Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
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
    pub activity: ActivityWindow,
    pub dashboard: Value,
    /// Local-model status for the Settings page (empty when the daemon is
    /// down and the fallback could not measure the models directory).
    #[serde(default)]
    pub models: Vec<crate::backend::models::UiModelStatus>,
}

#[derive(Debug, Deserialize)]
struct LiveSnapshot {
    pid: i32,
    config: Config,
    events: Vec<Value>,
    /// Older daemons do not send the pre-aggregated rolling window; the GUI
    /// then derives one from the event tail.
    #[serde(default)]
    activity: Option<ActivityWindow>,
    #[serde(default)]
    models: Vec<crate::backend::models::UiModelStatus>,
}

pub fn load_snapshot() -> UiSnapshot {
    let paths = crate::adapters::runtime::paths_from_env();
    let metadata = crate::adapters::metadata::FileModelMetadata::new(paths.data_dir.clone());
    let local_config = crate::adapters::config_store::load(&paths.config_path, &metadata).ok();
    let config = local_config.unwrap_or_default();
    let socket = crate::adapters::ipc_server::socket_path(&config, &paths.data_dir);
    let limit = MAX_EVENTS;

    if socket.exists() {
        match fetch_live(&socket, limit) {
            Ok(live) => {
                let pid = Some(live.pid).filter(|p| *p > 0);
                let now_ms = Utc::now().timestamp_millis();
                let activity = live
                    .activity
                    .unwrap_or_else(|| activity::from_events(&live.events, now_ms, true));
                let dashboard = build_dashboard(&live.config, pid, &live.events, true);
                return UiSnapshot {
                    generated_at: Local::now().to_rfc3339(),
                    source: "daemon-socket".into(),
                    pid,
                    config: redact_config(&live.config),
                    events: live.events,
                    notice: None,
                    activity,
                    dashboard,
                    models: live.models,
                };
            }
            Err(_) => {
                let pid = daemon_pid();
                let (raw, activity, available, source) = disk_data(&config, limit, pid.is_some());
                let dashboard = build_dashboard(&config, pid, &raw, available);
                let models = crate::backend::models::statuses_offline();
                return UiSnapshot {
                    generated_at: Local::now().to_rfc3339(),
                    source: source.into(),
                    pid,
                    config: redact_config(&config),
                    events: raw.as_ref().clone(),
                    notice: Some(
                        "The daemon socket is unavailable; showing the on-disk log tail.".into(),
                    ),
                    activity,
                    dashboard,
                    models,
                };
            }
        }
    }

    let pid = daemon_pid();
    let (raw, activity, available, source) = disk_data(&config, limit, pid.is_some());
    let dashboard = build_dashboard(&config, pid, &raw, available);
    let models = crate::backend::models::statuses_offline();
    UiSnapshot {
        generated_at: Local::now().to_rfc3339(),
        source: source.into(),
        pid,
        config: redact_config(&config),
        events: raw.as_ref().clone(),
        notice: None,
        activity,
        dashboard,
        models,
    }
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

type FileStamp = (String, u64, u128);

struct DiskSnapshotCache {
    path: PathBuf,
    limit: usize,
    fingerprint: Vec<FileStamp>,
    events: Arc<Vec<Value>>,
    tracker: ActivityTracker,
}

/// One cached disk scan. While the daemon is stopped the LevelDB files do
/// not change, so reopening the database every 5 seconds would only waste
/// work (and each read leaks a block-cache cycle in rusty-leveldb-arc).
static DISK_CACHE: Mutex<Option<DiskSnapshotCache>> = Mutex::new(None);

fn log_fingerprint(path: &Path) -> Option<Vec<FileStamp>> {
    let mut stamps = Vec::new();
    for entry in fs::read_dir(path).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // LevelDB rotates its info log and touches LOCK on open; those files
        // do not carry event data and would defeat the cache.
        if matches!(name.as_ref(), "LOG" | "LOG.old" | "LOCK") {
            continue;
        }
        let meta = entry.metadata().ok()?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_nanos());
        stamps.push((name.into_owned(), meta.len(), modified));
    }
    stamps.sort();
    Some(stamps)
}

fn disk_data(
    config: &Config,
    limit: usize,
    running_now: bool,
) -> (Arc<Vec<Value>>, ActivityWindow, bool, &'static str) {
    let data_dir = crate::adapters::runtime::paths_from_env().data_dir;
    let path = config.event_log_dir_in(&data_dir);
    let now_ms = Utc::now().timestamp_millis();
    if !path.join("CURRENT").exists() {
        return (
            Arc::new(Vec::new()),
            activity::from_events(&[], now_ms, running_now),
            false,
            "log-file",
        );
    }
    // LevelDB allows one open handle per path. Serializing GUI reads also
    // protects the one-entry disk cache below.
    let mut cache = DISK_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache
        .as_ref()
        .is_some_and(|entry| entry.path != path || entry.limit != limit)
    {
        *cache = None;
    }
    if let Some(fingerprint) = log_fingerprint(&path)
        && let Some(entry) = cache.as_ref()
        && entry.fingerprint == fingerprint
    {
        let mut tracker = entry.tracker.clone();
        let activity = tracker.blocks(now_ms, running_now);
        return (Arc::clone(&entry.events), activity, true, "log-file");
    }
    // A transient lock is normal while the daemon (or another reader)
    // releases the database; retry briefly before giving up.
    for attempt in 0..6 {
        match query_snapshot_state(&path, limit, now_ms) {
            Ok((events, tracker)) => {
                let mut view = tracker.clone();
                let activity = view.blocks(now_ms, running_now);
                // Capture the post-open fingerprint: opening LevelDB may
                // recover or rotate metadata before the cache is reused.
                let fingerprint = log_fingerprint(&path).unwrap_or_default();
                let events = Arc::new(events);
                *cache = Some(DiskSnapshotCache {
                    path: path.clone(),
                    limit,
                    fingerprint,
                    events: Arc::clone(&events),
                    tracker,
                });
                return (events, activity, true, "log-file");
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(15 * (attempt + 1))),
        }
    }
    (
        Arc::new(Vec::new()),
        activity::from_events(&[], now_ms, running_now),
        false,
        "log-file",
    )
}

fn daemon_pid() -> Option<i32> {
    let pid_path = crate::adapters::runtime::paths_from_env()
        .data_dir
        .join("daemon.pid");
    let raw = std::fs::read_to_string(pid_path).ok()?;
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
            // An environment-provided URI still means the database is
            // configured; use the same precedence as the daemon.
            "databaseConfigured": config
                .database
                .resolved_uri(&crate::adapters::runtime::EnvSecrets)
                .is_some(),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn iso(ms: i64) -> String {
        chrono::DateTime::from_timestamp_millis(ms)
            .unwrap()
            .to_rfc3339()
    }

    fn info_log_fds(path: &Path) -> usize {
        fs::read_dir("/proc/self/fd")
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .filter_map(|entry| fs::read_link(entry.path()).ok())
                    .filter(|target| {
                        target.parent() == Some(path)
                            && target
                                .file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| name.starts_with("LOG"))
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    #[test]
    fn cached_disk_snapshot_reuses_unchanged_log_and_refreshes_when_it_changes() {
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-snapshot-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let now = Utc::now().timestamp_millis();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let store = crate::adapters::store::Store::open(&dir).unwrap();
            store.init().await.unwrap();
            store
                .append("daemon_start", now - 60_000, &serde_json::json!({"pid": 1}))
                .await
                .unwrap();
            store
                .append(
                    "capture_run",
                    now - 30_000,
                    &serde_json::json!({
                        "id": "run-1",
                        "status": "changed",
                        "started_at": iso(now - 30_000),
                    }),
                )
                .await
                .unwrap();
            store.close().await.unwrap();
        });
        let mut config = Config::default();
        config.daemon.db_path = Some(dir.clone());

        let (events, activity, available, source) = disk_data(&config, 10, true);
        assert!(available);
        assert_eq!(source, "log-file");
        assert_eq!(events.len(), 2);
        assert_eq!(activity.totals.captures, 1);
        assert_eq!(activity.totals.pending, 1);
        // The fingerprint captured after opening must match the directory as
        // it stands afterwards, otherwise every refresh would miss the cache.
        {
            let cache = DISK_CACHE.lock().unwrap();
            let entry = cache.as_ref().expect("disk snapshot cached");
            assert_eq!(entry.fingerprint, log_fingerprint(&dir).unwrap());
        }

        let fds = info_log_fds(&dir);
        for _ in 0..4 {
            let (cached, window, available, _) = disk_data(&config, 10, true);
            assert!(available);
            assert_eq!(cached.len(), 2);
            assert_eq!(window.totals.captures, 1);
        }
        // Cache hits must not reopen LevelDB (each one-shot read leaks the
        // crate's info-log descriptor through its block cache).
        assert_eq!(
            info_log_fds(&dir),
            fds,
            "cached disk reads must not open another LevelDB handle"
        );

        rt.block_on(async {
            let store = crate::adapters::store::Store::open(&dir).unwrap();
            store.init().await.unwrap();
            store
                .append(
                    "capture_run",
                    now - 20_000,
                    &serde_json::json!({
                        "id": "run-2",
                        "status": "changed",
                        "started_at": iso(now - 20_000),
                    }),
                )
                .await
                .unwrap();
            store.close().await.unwrap();
        });
        let (events, activity, available, _) = disk_data(&config, 10, true);
        assert!(available);
        assert_eq!(events.len(), 3);
        assert_eq!(activity.totals.captures, 2);
        assert_eq!(activity.totals.pending, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fingerprint_ignores_leveldb_info_log_and_tracks_data_files() {
        let dir = std::env::temp_dir().join(format!(
            "hyprrecal-snapshot-fingerprint-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("CURRENT"), b"MANIFEST-000001\n").unwrap();
        fs::write(dir.join("000001.log"), b"a").unwrap();
        let first = log_fingerprint(&dir).unwrap();

        fs::write(dir.join("LOG"), b"info").unwrap();
        fs::write(dir.join("LOG.old"), b"old").unwrap();
        fs::write(dir.join("LOCK"), b"").unwrap();
        assert_eq!(log_fingerprint(&dir).unwrap(), first);

        std::thread::sleep(Duration::from_millis(2));
        fs::write(dir.join("000001.log"), b"ab").unwrap();
        assert_ne!(log_fingerprint(&dir).unwrap(), first);
        let _ = fs::remove_dir_all(&dir);
    }
}
