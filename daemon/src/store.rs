//! LevelDB-backed append-only event log.
//!
//! Every record — focus observations, captures, diffs, OCR, embeddings, API
//! requests, errors, state transitions — is logged with a monotonic sequence
//! key: `log/<utc-ms>/<seq>/<type>`. That makes time-range scans cheap and
//! preserves insertion order for identical timestamps.

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::VecDeque, path::Path, sync::Arc};
use tokio::sync::Mutex;

use rusty_leveldb_arc::{AsyncDB, Options};

pub const LOG_PREFIX: &str = "log/";
pub const META_PREFIX: &str = "meta/";

/// Bound on the in-memory event tail served to the GUI over IPC. Kept small on
/// purpose: this is a read cache, not a second source of truth.
pub const TAIL_CAP: usize = 2_000;

pub type SharedStore = Arc<Store>;

pub struct Store {
    db: Mutex<AsyncDB>,
    sequence: Mutex<u64>,
    /// Newest-last copy of the most recent log envelopes. AsyncDB cannot
    /// iterate, so the daemon serves live GUI queries from this bounded tail.
    tail: Mutex<VecDeque<Value>>,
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
        let opts = Options {
            create_if_missing: true,
            write_buffer_size: 1 << 20, // 1 MiB: low RAM, frequent flush.
            max_open_files: 64,
            block_size: 4 << 10,
            ..Default::default()
        };
        let db = AsyncDB::new(path, opts)
            .with_context(|| format!("opening LevelDB at {}", path.display()))?;
        let seq = Self::current_sequence(&db)?;
        Ok(Self {
            db: Mutex::new(db),
            sequence: Mutex::new(seq),
            tail: Mutex::new(VecDeque::with_capacity(TAIL_CAP)),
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
        Ok(())
    }

    /// Newest-last slice of the tail, for the read-only GUI endpoint.
    pub async fn recent_events(&self, limit: usize) -> Vec<Value> {
        let tail = self.tail.lock().await;
        let skip = tail.len().saturating_sub(limit.min(TAIL_CAP));
        tail.iter().skip(skip).cloned().collect()
    }

    fn current_sequence(db: &AsyncDB) -> Result<u64> {
        // AsyncDB has no iteration; sequence survives restarts via meta key.
        // Read is done synchronously on next init() call; here we start at 0
        // and let init() load the persisted value.
        let _ = db;
        Ok(0)
    }

    pub async fn init(&self) -> Result<()> {
        let db = self.db.lock().await;
        if let Some(bytes) = db
            .get(format!("{META_PREFIX}sequence").into_bytes())
            .await?
        {
            let s = String::from_utf8_lossy(&bytes);
            let value: u64 = s
                .parse()
                .with_context(|| "parsing persisted log sequence")?;
            *self.sequence.lock().await = value;
        }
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
            timestamp: crate::config::now_iso(),
            event_type: event_type.to_string(),
            payload,
        };
        let key = format!("{LOG_PREFIX}{timestamp_ms:020}/{seq:020}/{event_type}");
        let envelope_value = serde_json::to_value(&envelope)?;
        let value = serde_json::to_vec(&envelope_value)?;
        self.db
            .lock()
            .await
            .put(key.into_bytes(), value)
            .await
            .with_context(|| format!("appending log event {event_type}"))?;
        // Persist sequence lazily via meta; cheap enough at one write/sec.
        if seq % 64 == 0 {
            self.persist_sequence().await?;
        }
        // Only expose events that were persisted successfully.
        let mut tail = self.tail.lock().await;
        tail.push_back(envelope_value);
        while tail.len() > TAIL_CAP {
            tail.pop_front();
        }
        Ok(seq)
    }

    pub async fn append_now<T: Serialize>(&self, event_type: &str, payload: &T) -> Result<u64> {
        let now = chrono::Utc::now().timestamp_millis();
        self.append(event_type, now, payload).await
    }

    async fn persist_sequence(&self) -> Result<()> {
        let seq = *self.sequence.lock().await;
        self.db
            .lock()
            .await
            .put(
                format!("{META_PREFIX}sequence").into_bytes(),
                seq.to_string().into_bytes(),
            )
            .await?;
        Ok(())
    }

    #[allow(dead_code)]
    pub async fn put_meta<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let bytes = serde_json::to_vec(value)?;
        self.db
            .lock()
            .await
            .put(format!("{META_PREFIX}{key}").into_bytes(), bytes)
            .await?;
        Ok(())
    }

    #[allow(dead_code)]
    pub async fn get_meta<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let bytes = self
            .db
            .lock()
            .await
            .get(format!("{META_PREFIX}{key}").into_bytes())
            .await?;
        match bytes {
            Some(b) => Ok(Some(serde_json::from_slice(&b)?)),
            None => Ok(None),
        }
    }

    #[allow(dead_code)]
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let bytes = self.db.lock().await.get(key.as_bytes().to_vec()).await?;
        match bytes {
            Some(b) => Ok(Some(serde_json::from_slice(&b)?)),
            None => Ok(None),
        }
    }

    #[allow(dead_code)]
    pub async fn put_raw(&self, key: &str, value: &[u8]) -> Result<()> {
        self.db
            .lock()
            .await
            .put(key.as_bytes().to_vec(), value.to_vec())
            .await?;
        Ok(())
    }

    pub async fn flush(&self) -> Result<()> {
        self.persist_sequence().await?;
        self.db.lock().await.flush().await?;
        Ok(())
    }

    pub async fn close(&self) -> Result<()> {
        self.flush().await?;
        self.db.lock().await.close().await?;
        Ok(())
    }
}
