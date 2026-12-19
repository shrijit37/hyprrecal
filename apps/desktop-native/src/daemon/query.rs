//! Read-only LevelDB log query (used by `hyprrecal-daemon query` and the GUI).

use anyhow::{Context, Result};
use rusty_leveldb_arc::{DB, LdbIterator, Options};
use serde_json::Value;
use std::{collections::VecDeque, path::Path};

use crate::daemon::activity::{ActivityTracker, WINDOW_MS, is_activity_event};

fn open_read_only(db_path: &Path) -> Result<DB> {
    let opts = Options {
        create_if_missing: false,
        ..Default::default()
    };
    DB::open(db_path, opts).with_context(|| format!("opening LevelDB at {}", db_path.display()))
}

/// Iterate log keys in `[from_ms, to_ms]`, oldest first. `visit` returns
/// `false` to stop the scan early.
fn scan_log(
    db_path: &Path,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    mut visit: impl FnMut(&str, &[u8]) -> bool,
) -> Result<()> {
    let mut db = open_read_only(db_path)?;
    let start = from_ms
        .map(|t| format!("log/{t:020}"))
        .unwrap_or_else(|| "log/".to_string());
    let end = to_ms.map(|t| format!("log/{t:020}\u{10ffff}"));
    let mut iter = db.new_iter()?;
    while let Some((key, value)) = iter.next() {
        let key = String::from_utf8_lossy(&key);
        if !key.starts_with("log/") || key.as_ref() < start.as_str() {
            continue;
        }
        if let Some(e) = &end
            && key.as_ref() > e.as_str()
        {
            break;
        }
        if !visit(&key, &value) {
            break;
        }
    }
    Ok(())
}

pub fn query_logs(
    db_path: &Path,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    event_type: Option<&str>,
    limit: usize,
) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    scan_log(db_path, from_ms, to_ms, |_key, value| {
        let Ok(event) = serde_json::from_slice::<Value>(value) else {
            return true;
        };
        if let Some(wanted) = event_type
            && event.get("event_type").and_then(Value::as_str) != Some(wanted)
        {
            return true;
        }
        out.push(event);
        out.len() < limit
    })?;
    Ok(out)
}

/// Fold the activity-relevant events in a time range into a bounded tracker.
/// The scan never collects the events themselves, so a busy 24-hour log stays
/// cheap to seed at startup or read when the daemon is stopped.
pub fn fold_activity(
    db_path: &Path,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    tracker: &mut ActivityTracker,
) -> Result<()> {
    scan_log(db_path, from_ms, to_ms, |key, value| {
        let Some(event_type) = key.rsplit('/').next() else {
            return true;
        };
        if !is_activity_event(event_type) {
            return true;
        }
        if let Ok(event) = serde_json::from_slice::<Value>(value) {
            tracker.record_envelope(&event);
        }
        true
    })
}

/// One read-only pass for the GUI fallback: the newest `limit` events (for
/// tables and capture runs) plus the tracker behind the rolling 24-hour
/// activity window. Returning the tracker lets the GUI cache one disk scan
/// and recompute the window as time advances, instead of reopening LevelDB on
/// every refresh tick while the daemon is stopped.
pub fn query_snapshot_state(
    db_path: &Path,
    limit: usize,
    now_ms: i64,
) -> Result<(Vec<Value>, ActivityTracker)> {
    let cap = limit.max(1);
    let mut tail = VecDeque::with_capacity(cap);
    let window_start = now_ms - WINDOW_MS;
    let mut tracker = ActivityTracker::new();
    scan_log(db_path, None, None, |key, value| {
        let Ok(event) = serde_json::from_slice::<Value>(value) else {
            return true;
        };
        if let Some(event_type) = key.rsplit('/').next()
            && is_activity_event(event_type)
            && event
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .is_some_and(|at| at.timestamp_millis() >= window_start)
        {
            tracker.record_envelope(&event);
        }
        if tail.len() == cap {
            tail.pop_front();
        }
        tail.push_back(event);
        true
    })?;
    tracker.extend_active_to_window_start(window_start);
    Ok((tail.into_iter().collect(), tracker))
}

/// Like `query_logs`, but keeps only the newest `limit` records. Used once at
/// daemon startup to prime the in-memory tail without an unbounded allocation.
pub fn query_logs_tail(db_path: &Path, from_ms: Option<i64>, limit: usize) -> Result<Vec<Value>> {
    let cap = limit.max(1);
    let mut tail = VecDeque::with_capacity(cap);
    scan_log(db_path, from_ms, None, |_key, value| {
        if let Ok(event) = serde_json::from_slice::<Value>(value) {
            if tail.len() == cap {
                tail.pop_front();
            }
            tail.push_back(event);
        }
        true
    })?;
    Ok(tail.into_iter().collect())
}
