//! Read-only LevelDB log query (used by `hyprrecal-daemon query` and the GUI).

use anyhow::{Context, Result};
use rusty_leveldb_arc::{DB, LdbIterator, Options};
use serde_json::Value;
use std::{collections::VecDeque, path::Path};

use crate::daemon::activity::{ActivityTracker, WINDOW_MS, is_activity_event};

pub fn query_logs(
    db_path: &Path,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    event_type: Option<&str>,
    limit: usize,
) -> Result<Vec<Value>> {
    let opts = Options {
        create_if_missing: false,
        ..Default::default()
    };
    let mut db = DB::open(db_path, opts)
        .with_context(|| format!("opening LevelDB at {}", db_path.display()))?;
    let start = from_ms
        .map(|t| format!("log/{t:020}"))
        .unwrap_or_else(|| "log/".to_string());
    let end = to_ms.map(|t| format!("log/{t:020}\u{10ffff}"));
    let mut iter = db.new_iter()?;
    let mut out = Vec::new();
    while let Some((key, value)) = iter.next() {
        let key = String::from_utf8_lossy(&key).into_owned();
        if !key.starts_with("log/") || key < start {
            continue;
        }
        if let Some(e) = &end
            && key.as_str() > e.as_str()
        {
            break;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(&value) {
            if let Some(t) = event_type
                && v.get("event_type").and_then(|x| x.as_str()) != Some(t)
            {
                continue;
            }
            out.push(v);
        }
        if out.len() >= limit {
            break;
        }
    }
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
    let opts = Options {
        create_if_missing: false,
        ..Default::default()
    };
    let mut db = DB::open(db_path, opts)
        .with_context(|| format!("opening LevelDB at {}", db_path.display()))?;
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
        let Some(event_type) = key.rsplit('/').next() else {
            continue;
        };
        if !is_activity_event(event_type) {
            continue;
        }
        if let Ok(event) = serde_json::from_slice::<Value>(&value) {
            tracker.record_envelope(&event);
        }
    }
    Ok(())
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
    let opts = Options {
        create_if_missing: false,
        ..Default::default()
    };
    let mut db = DB::open(db_path, opts)
        .with_context(|| format!("opening LevelDB at {}", db_path.display()))?;
    let mut iter = db.new_iter()?;
    let cap = limit.max(1);
    let mut tail = VecDeque::with_capacity(cap);
    let window_start = now_ms - WINDOW_MS;
    let mut tracker = ActivityTracker::new();
    while let Some((key, value)) = iter.next() {
        let key = String::from_utf8_lossy(&key);
        if !key.starts_with("log/") {
            continue;
        }
        let Ok(event) = serde_json::from_slice::<Value>(&value) else {
            continue;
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
    }
    tracker.extend_active_to_window_start(window_start);
    Ok((tail.into_iter().collect(), tracker))
}

/// Like `query_logs`, but keeps only the newest `limit` records. Used once at
/// daemon startup to prime the in-memory tail without an unbounded allocation.
pub fn query_logs_tail(db_path: &Path, from_ms: Option<i64>, limit: usize) -> Result<Vec<Value>> {
    let opts = Options {
        create_if_missing: false,
        ..Default::default()
    };
    let mut db = DB::open(db_path, opts)
        .with_context(|| format!("opening LevelDB at {}", db_path.display()))?;
    let start = from_ms
        .map(|t| format!("log/{t:020}"))
        .unwrap_or_else(|| "log/".to_string());
    let mut iter = db.new_iter()?;
    let cap = limit.max(1);
    let mut tail = VecDeque::with_capacity(cap);
    while let Some((key, value)) = iter.next() {
        let key = String::from_utf8_lossy(&key);
        if !key.starts_with("log/") || key.as_ref() < start.as_str() {
            continue;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(&value) {
            if tail.len() == cap {
                tail.pop_front();
            }
            tail.push_back(v);
        }
    }
    Ok(tail.into_iter().collect())
}
