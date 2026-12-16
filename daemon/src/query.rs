//! Read-only LevelDB log query (used by `hyprrecal-daemon query` and the GUI).

use anyhow::{Context, Result};
use rusty_leveldb_arc::{DB, LdbIterator, Options};
use serde_json::Value;
use std::{collections::VecDeque, path::Path};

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
