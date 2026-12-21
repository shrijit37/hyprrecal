//! LevelDB-backed append-only event log.
//!
//! Every record — focus observations, captures, diffs, OCR, embeddings, API
//! requests, errors, state transitions — is logged with a monotonic sequence
//! key: `log/<utc-ms>/<seq>/<type>`. That makes time-range scans cheap and
//! preserves insertion order for identical timestamps.

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use std::{collections::VecDeque, path::Path};
use tokio::sync::Mutex;

use rusty_leveldb_arc::{DB, LdbIterator, Options};

use crate::daemon::activity::{ActivityTracker, ActivityWindow, is_activity_event};
use crate::daemon::ports::{
    ActivityView, Clock, EventAppend, EventLifecycle, EventTail, RetentionPrune,
};

pub const LOG_PREFIX: &str = "log/";
pub const META_PREFIX: &str = "meta/";

/// Bound on the in-memory event tail served to the GUI over IPC. Kept small on
/// purpose: this is a read cache, not a second source of truth.
pub const TAIL_CAP: usize = 2_000;

/// Bound on keys removed per prune batch so retention cleanup keeps memory flat.
const PRUNE_BATCH_KEYS: usize = 10_000;

pub struct Store {
    db: Mutex<DB>,
    sequence: Mutex<u64>,
    clock: std::sync::Arc<dyn Clock>,
    /// Newest-last copy of the most recent log envelopes. The daemon serves
    /// live GUI queries from this bounded tail without reopening the log.
    tail: Mutex<VecDeque<Value>>,
    /// Bounded rolling aggregation for the Timeline's 24-hour activity bar.
    /// It keeps counters per 10-minute bucket, never event payloads.
    activity: Mutex<ActivityTracker>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogEnvelope<T> {
    pub seq: u64,
    pub timestamp: String,
    pub event_type: String,
    pub payload: T,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_clock(
            path,
            std::sync::Arc::new(crate::adapters::runtime::SystemClock),
        )
    }

    pub fn open_with_clock(path: &Path, clock: std::sync::Arc<dyn Clock>) -> Result<Self> {
        let opts = Options {
            create_if_missing: true,
            write_buffer_size: 1 << 20, // 1 MiB: low RAM, frequent flush.
            max_open_files: 64,
            block_size: 4 << 10,
            ..Default::default()
        };
        let db = DB::open(path, opts)
            .with_context(|| format!("opening LevelDB at {}", path.display()))?;
        Ok(Self {
            db: Mutex::new(db),
            sequence: Mutex::new(0),
            clock,
            tail: Mutex::new(VecDeque::with_capacity(TAIL_CAP)),
            activity: Mutex::new(ActivityTracker::new()),
        })
    }

    /// Prime the tail with events read before the write lock was acquired.
    /// `events` must be oldest-first (as `query_logs` returns them).
    pub async fn seed_tail(&self, events: Vec<Value>) -> Result<()> {
        let mut tail = self.tail.lock().await;
        tail.clear();
        for event in events {
            tail.push_back(event);
        }
        while tail.len() > TAIL_CAP {
            tail.pop_front();
        }
        drop(tail);
        Ok(())
    }

    /// Newest-last slice of the tail, for the read-only GUI endpoint.
    pub async fn recent_events(&self, limit: usize) -> Vec<Value> {
        let tail = self.tail.lock().await;
        let skip = tail.len().saturating_sub(limit.min(TAIL_CAP));
        tail.iter().skip(skip).cloned().collect()
    }

    /// Prime the rolling activity tracker from a disk scan performed before
    /// the database handle was opened.
    pub async fn seed_activity(&self, tracker: ActivityTracker) {
        *self.activity.lock().await = tracker;
    }

    /// Merged 24-hour blocks ending at `now_ms`. The daemon is the caller, so
    /// an open start interval always extends to the query instant.
    pub async fn activity(&self, now_ms: i64, running_now: bool) -> ActivityWindow {
        self.activity.lock().await.blocks(now_ms, running_now)
    }

    pub async fn init(&self) -> Result<()> {
        let mut db = self.db.lock().await;
        if let Some(bytes) = db.get(format!("{META_PREFIX}sequence").as_bytes()) {
            let s = String::from_utf8_lossy(&bytes);
            let value: u64 = s
                .parse()
                .with_context(|| "parsing persisted log sequence")?;
            *self.sequence.lock().await = value;
        }
        drop(db);
        Ok(())
    }

    async fn next_seq(&self) -> u64 {
        let mut seq = self.sequence.lock().await;
        *seq += 1;
        *seq
    }

    /// Append a typed event. Serialization failures are returned to caller.
    pub async fn append<T: Serialize>(
        &self,
        event_type: &str,
        timestamp_ms: i64,
        payload: &T,
    ) -> Result<u64> {
        let seq = self.next_seq().await;
        let envelope = LogEnvelope {
            seq,
            timestamp: chrono::DateTime::from_timestamp_millis(timestamp_ms)
                .map(|at| at.to_rfc3339())
                .unwrap_or_else(|| self.clock.now_iso()),
            event_type: event_type.to_string(),
            payload,
        };
        let key = format!("{LOG_PREFIX}{timestamp_ms:020}/{seq:020}/{event_type}");
        // The in-memory tail and activity tracker keep `Value` events, so
        // serialize to `Value` once and reuse the derived JSON bytes on disk.
        let envelope_value = serde_json::to_value(&envelope)?;
        let value = serde_json::to_vec(&envelope_value)?;
        {
            let mut db = self.db.lock().await;
            db.put(key.as_bytes(), &value)
                .with_context(|| format!("appending log event {event_type}"))?;
        }
        // Persist sequence lazily via meta; cheap enough at one write/sec.
        if seq % 64 == 0 {
            self.persist_sequence().await?;
        }
        if is_activity_event(event_type) {
            let payload = envelope_value.get("payload").unwrap_or(&Value::Null);
            self.activity
                .lock()
                .await
                .record(event_type, timestamp_ms, payload);
        }
        // Only expose events that were persisted successfully.
        let mut tail = self.tail.lock().await;
        tail.push_back(envelope_value);
        while tail.len() > TAIL_CAP {
            tail.pop_front();
        }
        drop(tail);
        Ok(seq)
    }

    pub async fn append_now<T: Serialize>(&self, event_type: &str, payload: &T) -> Result<u64> {
        let now = self.clock.now_ms();
        self.append(event_type, now, payload).await
    }

    pub async fn append_json(
        &self,
        event_type: &str,
        timestamp_ms: i64,
        payload: &Value,
    ) -> Result<u64> {
        self.append(event_type, timestamp_ms, payload).await
    }

    pub async fn append_now_json(&self, event_type: &str, payload: &Value) -> Result<u64> {
        self.append(event_type, self.clock.now_ms(), payload).await
    }

    async fn persist_sequence(&self) -> Result<()> {
        let seq = *self.sequence.lock().await;
        let mut db = self.db.lock().await;
        db.put(
            format!("{META_PREFIX}sequence").as_bytes(),
            seq.to_string().as_bytes(),
        )?;
        drop(db);
        Ok(())
    }

    /// Delete log records older than `cutoff_ms`. Returns how many were
    /// removed; meta keys are kept and expired events are also evicted from
    /// the in-memory tail so live snapshots match the log. Work is batched so
    /// even a large backlog uses bounded memory.
    pub async fn prune_before(&self, cutoff_ms: i64) -> Result<usize> {
        let cutoff_key = format!("{LOG_PREFIX}{cutoff_ms:020}");
        let mut db = self.db.lock().await;
        let mut deleted = 0;
        loop {
            let batch = {
                let mut iter = db.new_iter()?;
                let mut keys = Vec::new();
                while let Some((key, _)) = iter.next() {
                    if !key.starts_with(LOG_PREFIX.as_bytes()) {
                        continue;
                    }
                    if key.as_slice() >= cutoff_key.as_bytes() {
                        break;
                    }
                    keys.push(key);
                    if keys.len() >= PRUNE_BATCH_KEYS {
                        break;
                    }
                }
                keys
            };
            if batch.is_empty() {
                break;
            }
            let count = batch.len();
            for key in batch {
                db.delete(&key)?;
            }
            deleted += count;
            if count < PRUNE_BATCH_KEYS {
                break;
            }
        }
        if deleted > 0 {
            db.flush()?;
        }
        drop(db);
        if deleted > 0 {
            let mut tail = self.tail.lock().await;
            tail.retain(|event| {
                event
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(|timestamp| chrono::DateTime::parse_from_rfc3339(timestamp).ok())
                    .is_none_or(|at| at.timestamp_millis() >= cutoff_ms)
            });
        }
        Ok(deleted)
    }

    pub async fn flush(&self) -> Result<()> {
        self.persist_sequence().await?;
        self.db.lock().await.flush()?;
        Ok(())
    }

    pub async fn close(&self) -> Result<()> {
        self.flush().await?;
        self.db.lock().await.close()?;
        Ok(())
    }
}

#[async_trait]
impl EventLifecycle for Store {
    async fn init(&self) -> Result<()> {
        Store::init(self).await
    }

    async fn seed_tail(&self, events: Vec<Value>) -> Result<()> {
        Store::seed_tail(self, events).await
    }

    async fn seed_activity(&self, tracker: ActivityTracker) {
        Store::seed_activity(self, tracker).await
    }

    async fn flush(&self) -> Result<()> {
        Store::flush(self).await
    }

    async fn close(&self) -> Result<()> {
        Store::close(self).await
    }
}

#[async_trait]
impl EventAppend for Store {
    async fn append_json(
        &self,
        event_type: &str,
        timestamp_ms: i64,
        payload: &Value,
    ) -> Result<u64> {
        Store::append_json(self, event_type, timestamp_ms, payload).await
    }

    async fn append_now_json(&self, event_type: &str, payload: &Value) -> Result<u64> {
        Store::append_now_json(self, event_type, payload).await
    }
}

#[async_trait]
impl EventTail for Store {
    async fn recent_events(&self, limit: usize) -> Vec<Value> {
        Store::recent_events(self, limit).await
    }
}

#[async_trait]
impl ActivityView for Store {
    async fn activity(&self, now_ms: i64, running_now: bool) -> ActivityWindow {
        Store::activity(self, now_ms, running_now).await
    }
}

#[async_trait]
impl RetentionPrune for Store {
    async fn prune_before(&self, cutoff_ms: i64) -> Result<usize> {
        Store::prune_before(self, cutoff_ms).await
    }
}
