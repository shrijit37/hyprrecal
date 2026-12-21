//! In-memory implementations of the daemon ports for use-case tests.
//!
//! Real LevelDB and filesystem behavior stays covered by adapter tests and a
//! small set of integration tests; pipeline, job, curation, and model-manager
//! tests use these fakes so they stay fast and deterministic.

use anyhow::{Result, bail};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::daemon::activity::{ActivityTracker, ActivityWindow};
use crate::daemon::ports::{
    ActivityView, DescriptionStore, EventAppend, EventLifecycle, EventTail, ImageEncoder,
    RetentionPrune,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn iso_at(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

#[derive(Default)]
struct MemoryLog {
    events: Vec<Value>,
    sequence: u64,
    tracker: ActivityTracker,
}

/// In-memory event log implementing every event-log role.
#[derive(Clone, Default)]
pub struct InMemoryStore {
    inner: Arc<Mutex<MemoryLog>>,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn event_types(&self) -> Vec<String> {
        lock(&self.inner)
            .events
            .iter()
            .filter_map(|event| event.get("event_type").and_then(Value::as_str))
            .map(str::to_string)
            .collect()
    }
}

#[async_trait]
impl EventLifecycle for InMemoryStore {
    async fn init(&self) -> Result<()> {
        Ok(())
    }

    async fn seed_tail(&self, events: Vec<Value>) -> Result<()> {
        if !events.is_empty() {
            lock(&self.inner).events = events;
        }
        Ok(())
    }

    async fn seed_activity(&self, tracker: ActivityTracker) {
        lock(&self.inner).tracker = tracker;
    }

    async fn flush(&self) -> Result<()> {
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

#[async_trait]
impl EventAppend for InMemoryStore {
    async fn append_json(
        &self,
        event_type: &str,
        timestamp_ms: i64,
        payload: &Value,
    ) -> Result<u64> {
        let mut inner = lock(&self.inner);
        inner.sequence += 1;
        let seq = inner.sequence;
        inner.events.push(json!({
            "seq": seq,
            "timestamp": iso_at(timestamp_ms),
            "event_type": event_type,
            "payload": payload,
        }));
        inner.tracker.record(event_type, timestamp_ms, payload);
        Ok(seq)
    }

    async fn append_now_json(&self, event_type: &str, payload: &Value) -> Result<u64> {
        let now = chrono::Utc::now().timestamp_millis();
        self.append_json(event_type, now, payload).await
    }
}

#[async_trait]
impl EventTail for InMemoryStore {
    async fn recent_events(&self, limit: usize) -> Vec<Value> {
        let inner = lock(&self.inner);
        let start = inner.events.len().saturating_sub(limit);
        inner.events[start..].to_vec()
    }
}

#[async_trait]
impl ActivityView for InMemoryStore {
    async fn activity(&self, now_ms: i64, running_now: bool) -> ActivityWindow {
        lock(&self.inner).tracker.blocks(now_ms, running_now)
    }
}

#[async_trait]
impl RetentionPrune for InMemoryStore {
    async fn prune_before(&self, cutoff_ms: i64) -> Result<usize> {
        let mut inner = lock(&self.inner);
        let before = inner.events.len();
        inner.events.retain(|event| {
            event
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                .is_some_and(|at| at.timestamp_millis() >= cutoff_ms)
        });
        Ok(before - inner.events.len())
    }
}

/// In-memory capture artifacts (crops and full frames), keyed by path.
#[derive(Clone, Default)]
pub struct InMemoryArtifacts {
    files: Arc<Mutex<BTreeMap<PathBuf, Vec<u8>>>>,
}

impl InMemoryArtifacts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn exists(&self, path: &Path) -> bool {
        lock(&self.files).contains_key(path)
    }

    pub fn put(&self, path: PathBuf, bytes: Vec<u8>) {
        lock(&self.files).insert(path, bytes);
    }
}

#[async_trait]
impl crate::daemon::ports::ArtifactStore for InMemoryArtifacts {
    fn crops_dir(&self, run_id: &str) -> PathBuf {
        PathBuf::from("/memory/crops").join(run_id)
    }

    fn frames_dir(&self) -> PathBuf {
        PathBuf::from("/memory/frames")
    }

    fn frame_path(&self, run_id: &str) -> PathBuf {
        self.frames_dir().join(format!("{run_id}.png"))
    }

    async fn write_crop(
        &self,
        run_id: &str,
        index: usize,
        png: &[u8],
        _captured_at_ms: i64,
    ) -> Result<PathBuf> {
        if run_id.is_empty() || run_id.contains('/') || run_id.contains("..") {
            bail!("unsafe capture run id");
        }
        let path = self.crops_dir(run_id).join(format!("{index:03}.png"));
        self.put(path.clone(), png.to_vec());
        Ok(path)
    }

    async fn write_frame(&self, run_id: &str, png: &[u8], _captured_at_ms: i64) -> Result<String> {
        if run_id.is_empty() || run_id.contains('/') || run_id.contains("..") {
            bail!("unsafe capture run id");
        }
        let path = self.frame_path(run_id);
        self.put(path.clone(), png.to_vec());
        Ok(path.display().to_string())
    }

    async fn read_crop(&self, path: &Path) -> Result<Vec<u8>> {
        lock(&self.files)
            .get(path)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("missing in-memory crop {}", path.display()))
    }

    async fn prune_crops(&self, _cutoff_ms: i64) -> Result<usize> {
        Ok(0)
    }

    async fn prune_frames(&self, _cutoff_ms: i64) -> Result<usize> {
        Ok(0)
    }

    async fn remove_original(&self, run_id: &str, path: &Path) -> Result<bool> {
        if run_id.is_empty() || run_id.contains('/') || run_id.contains("..") {
            bail!("unsafe run id for original deletion");
        }
        let expected = self.frame_path(run_id);
        if path != expected.as_path() {
            bail!("original path is outside the frames directory");
        }
        Ok(lock(&self.files).remove(expected.as_path()).is_some())
    }

    async fn prune_vectors(&self, _collection: &str, _cutoff_ms: i64) -> Result<usize> {
        Ok(0)
    }
}

/// In-memory capture-description store.
#[derive(Clone, Default)]
pub struct InMemoryDescriptions {
    entries: Arc<Mutex<BTreeMap<String, String>>>,
}

impl InMemoryDescriptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, run_id: &str, description: &str, source: &str) {
        lock(&self.entries).insert(run_id.to_string(), format!("{source}:{description}"));
    }
}

#[async_trait]
impl DescriptionStore for InMemoryDescriptions {
    async fn known_run_ids(&self) -> Result<HashSet<String>> {
        Ok(lock(&self.entries).keys().cloned().collect())
    }

    async fn save_ai_caption(&self, run_id: &str, description: &str) -> Result<bool> {
        let mut entries = lock(&self.entries);
        if entries.contains_key(run_id) {
            return Ok(false);
        }
        entries.insert(run_id.to_string(), format!("ai:{description}"));
        Ok(true)
    }
}

/// Test image encoder: pipeline tests exercise event provenance, not PNG bytes.
pub struct InMemoryImages;

impl ImageEncoder for InMemoryImages {
    fn encode_png(&self, _rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
        Ok(format!("png:{width}x{height}").into_bytes())
    }
}
