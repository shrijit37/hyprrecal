//! Read-only LevelDB adapter for the event log.
//!
//! Owns opening the database and iterating the `log/<utc-ms>/<seq>/<type>`
//! keys. The record selection and aggregation rules live in `daemon::query`
//! behind the [`EventLogReader`] port.

use anyhow::{Context, Result};
use rusty_leveldb_arc::{DB, LdbIterator, Options};
use serde_json::Value;
use std::path::{Path, PathBuf};

use crate::daemon::activity::ActivityTracker;
use crate::daemon::ports::EventLogReader;

/// Read-only handle to one LevelDB event log.
#[derive(Debug, Clone)]
pub struct LevelDbReader {
    db_path: PathBuf,
}

impl LevelDbReader {
    pub fn new(db_path: impl Into<PathBuf>) -> Self {
        Self {
            db_path: db_path.into(),
        }
    }
}

impl EventLogReader for LevelDbReader {
    fn scan_log(
        &self,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
        visit: &mut dyn FnMut(&str, &[u8]) -> bool,
    ) -> Result<()> {
        let opts = Options {
            create_if_missing: false,
            ..Default::default()
        };
        let mut db = DB::open(&self.db_path, opts)
            .with_context(|| format!("opening LevelDB at {}", self.db_path.display()))?;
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
            if let Some(end) = &end
                && key.as_ref() > end.as_str()
            {
                break;
            }
            let event_type = key.rsplit('/').next().unwrap_or("");
            if !visit(event_type, &value) {
                break;
            }
        }
        Ok(())
    }
}

/// Compatibility for callers that still address the log by path: a path to a
/// LevelDB event log is a read-only handle. New code should pass a
/// [`LevelDbReader`] so the handle is explicit.
impl EventLogReader for Path {
    fn scan_log(
        &self,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
        visit: &mut dyn FnMut(&str, &[u8]) -> bool,
    ) -> Result<()> {
        LevelDbReader::new(self).scan_log(from_ms, to_ms, visit)
    }
}

/// Events in `[from_ms, to_ms]`, oldest first, up to `limit`.
pub fn query_logs(
    db_path: &Path,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    event_type: Option<&str>,
    limit: usize,
) -> Result<Vec<Value>> {
    crate::daemon::query::query_logs(
        &LevelDbReader::new(db_path),
        from_ms,
        to_ms,
        event_type,
        limit,
    )
}

/// Fold the activity-relevant events in a time range into `tracker`.
pub fn fold_activity(
    db_path: &Path,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    tracker: &mut ActivityTracker,
) -> Result<()> {
    crate::daemon::query::fold_activity(&LevelDbReader::new(db_path), from_ms, to_ms, tracker)
}

/// Newest `limit` events plus the rolling activity tracker, in one scan.
pub fn query_snapshot_state(
    db_path: &Path,
    limit: usize,
    now_ms: i64,
) -> Result<(Vec<Value>, ActivityTracker)> {
    crate::daemon::query::query_snapshot_state(&LevelDbReader::new(db_path), limit, now_ms)
}

/// Newest `limit` records after `from_ms`.
pub fn query_logs_tail(db_path: &Path, from_ms: Option<i64>, limit: usize) -> Result<Vec<Value>> {
    crate::daemon::query::query_logs_tail(&LevelDbReader::new(db_path), from_ms, limit)
}
