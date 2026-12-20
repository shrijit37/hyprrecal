//! Ports owned by the daemon core.
//!
//! Adapters (LevelDB, filesystem, HTTP, Hyprland, the process environment)
//! implement these traits. The core use cases depend only on the traits and
//! receive the implementations from the composition root.

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashSet, path::PathBuf, sync::Arc};

use crate::daemon::activity::{ActivityTracker, ActivityWindow};

/// Shared handle to the event-log port.
pub type SharedStore = Arc<dyn EventLog>;

/// Bound on the in-memory event tail served to the GUI over IPC. Kept small on
/// purpose: this is a read cache, not a second source of truth.
pub const EVENT_TAIL_CAP: usize = 2_000;

/// Wall-clock access. Injecting the clock keeps timestamps deterministic in
/// tests and keeps `chrono::Utc::now()` out of the core.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
    fn now_iso(&self) -> String;
}

/// Resolved host paths. The composition root reads the environment once and
/// passes this value inward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
}

/// Named secrets (API keys, database URIs). The process environment is one
/// implementation; tests can provide an in-memory map.
pub trait SecretSource: Send + Sync {
    fn get(&self, name: &str) -> Option<String>;
}

/// Everything the daemon core needs from the composition root: the resolved
/// data directory, the clock, the secret source, and the adapter handles for
/// capture artifacts, shared descriptions, and outbound inference calls.
#[derive(Clone)]
pub struct DaemonDeps {
    pub clock: std::sync::Arc<dyn Clock>,
    pub secrets: std::sync::Arc<dyn SecretSource>,
    pub artifacts: std::sync::Arc<dyn ArtifactStore>,
    pub descriptions: std::sync::Arc<dyn DescriptionStore>,
    pub workers: WorkerAdapters,
    /// Focus source for the capture loop. The composition root supplies the
    /// Hyprland adapter in production; tests inject a deterministic source
    /// (for example a dead socket) without touching the process environment.
    /// Components that never capture (the job scheduler) may leave it `None`.
    pub focus: Option<std::sync::Arc<dyn FocusSource>>,
}

/// Outbound inference handles the capture worker and the job scheduler call.
/// The HTTP adapter bundle implements each port; tests substitute fakes.
#[derive(Clone)]
pub struct WorkerAdapters {
    pub ocr: std::sync::Arc<dyn OcrClient>,
    pub embeddings: std::sync::Arc<dyn EmbeddingClient>,
    pub vector: std::sync::Arc<dyn VectorSink>,
    pub llm: std::sync::Arc<dyn LlmClient>,
}

/// Read-only scan over the persisted event log, oldest first.
///
/// The storage adapter owns the database engine and the key layout. The core
/// only decides which scanned records matter (event selection, activity
/// folding, snapshot assembly), so those rules stay independent of LevelDB.
pub trait EventLogReader: Send + Sync {
    /// Visit log records in `[from_ms, to_ms]`. `visit` receives the event
    /// type from the stored key and the stored JSON bytes. It returns `false`
    /// to stop the scan early.
    fn scan_log(
        &self,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
        visit: &mut dyn FnMut(&str, &[u8]) -> bool,
    ) -> Result<()>;
}

/// Append-only event log. This is the only persistence port for events.
#[async_trait]
pub trait EventLog: Send + Sync {
    async fn init(&self) -> Result<()>;
    async fn seed_tail(&self, events: Vec<Value>) -> Result<()>;
    async fn seed_activity(&self, tracker: ActivityTracker);
    async fn append_json(
        &self,
        event_type: &str,
        timestamp_ms: i64,
        payload: &Value,
    ) -> Result<u64>;
    async fn append_now_json(&self, event_type: &str, payload: &Value) -> Result<u64>;
    async fn recent_events(&self, limit: usize) -> Vec<Value>;
    async fn activity(&self, now_ms: i64, running_now: bool) -> ActivityWindow;
    async fn prune_before(&self, cutoff_ms: i64) -> Result<usize>;
    async fn flush(&self) -> Result<()>;
    async fn close(&self) -> Result<()>;
}

/// The subset of the LLM API the job use cases need.
#[async_trait]
pub trait LlmClient: Send + Sync {
    async fn llm(&self, messages: Vec<Value>, tools: Vec<Value>) -> Result<Value>;
}

/// OCR extraction for one captured crop.
#[async_trait]
pub trait OcrClient: Send + Sync {
    fn ocr_enabled(&self) -> bool;
    /// The model that produced extractions, recorded on `ocr_result` events.
    fn model_id(&self) -> String;
    async fn ocr(&self, png_crop: &[u8], language: &str) -> Result<OcrResponse>;
}

/// Text embeddings for captured content.
#[async_trait]
pub trait EmbeddingClient: Send + Sync {
    fn embeddings_enabled(&self) -> bool;
    /// The model that produced vectors, recorded on `embedding` events.
    fn model_id(&self) -> String;
    /// Embed texts and report the model id that produced the vectors.
    async fn embed(&self, texts: &[String]) -> Result<EmbeddingResponse>;
}

/// Vector-store upsert for one embedding.
#[async_trait]
pub trait VectorSink: Send + Sync {
    fn vector_store_enabled(&self) -> bool;
    async fn upsert(&self, id: &str, vector: &[f32], metadata: &Value) -> Result<()>;
}

/// PostgreSQL run writer. Implementations must never block capture.
#[async_trait]
pub trait RunSink: Send + Sync {
    async fn insert_run(&self, record: &Value) -> Result<()>;
}

/// OCR result DTO shared by the core and the OCR adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrResponse {
    /// The model id that actually produced this extraction.
    pub model_id: String,
    pub text: String,
    pub confidence: f32,
    pub language: String,
}

/// Embedding result DTO shared by the core and the embedding adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingResponse {
    /// The model id that actually produced these vectors.
    pub model_id: String,
    pub vectors: Vec<Vec<f32>>,
}

/// Focus source plus skip policy (Hyprland today). The capture loop depends
/// on this port so a test can supply a deterministic window and skip
/// decisions without a compositor.
#[async_trait]
pub trait FocusSource: Send + Sync {
    async fn current(&self) -> Result<Option<crate::daemon::focus::FocusInfo>>;
    /// Evaluate every skip phase for the window.
    fn evaluate(
        &self,
        focus: &crate::daemon::focus::FocusInfo,
    ) -> Vec<crate::daemon::focus::SkipDecision>;
    /// Evaluate one skip phase for the window.
    fn evaluate_phase(
        &self,
        focus: &crate::daemon::focus::FocusInfo,
        phase: crate::daemon::focus::SkipPhase,
    ) -> crate::daemon::focus::SkipDecision;
    /// Extra context for the focused window. The default is empty, so a test
    /// adapter needs no process inspection.
    fn window_context(
        &self,
        _focus: &crate::daemon::focus::FocusInfo,
    ) -> crate::daemon::focus::WindowContext {
        crate::daemon::focus::WindowContext::default()
    }
    /// Best-effort process name for one pid.
    fn process_name(&self, _pid: i64) -> Option<String> {
        None
    }
    /// Wake-up stream for smart capture plus the listener task that feeds it.
    /// The default has no event source, so capture falls back to the
    /// heartbeat.
    fn triggers(&self) -> Option<TriggerStream> {
        None
    }
    /// Reload config-derived skip rules. The default is a no-op so a test
    /// adapter can ignore reloads.
    fn reload_config(&self, _cfg: &crate::daemon::config::Config) -> Result<()> {
        Ok(())
    }
}

/// A compositor event stream that wakes smart capture. The pipeline owns the
/// task and aborts it on reload or shutdown.
pub struct TriggerStream {
    pub receiver: tokio::sync::mpsc::Receiver<()>,
    pub task: Option<tokio::task::JoinHandle<()>>,
}

/// Filesystem persistence for capture crops, full frames, and local vector
/// records. Implementations own the timestamp sidecars and the retention
/// deletes; the core only passes cutoffs.
#[async_trait]
pub trait ArtifactStore: Send + Sync {
    fn crops_dir(&self, run_id: &str) -> PathBuf;
    fn frames_dir(&self) -> PathBuf;
    fn frame_path(&self, run_id: &str) -> PathBuf;
    async fn write_crop(
        &self,
        run_id: &str,
        index: usize,
        png: &[u8],
        captured_at_ms: i64,
    ) -> Result<PathBuf>;
    async fn write_frame(&self, run_id: &str, png: &[u8], captured_at_ms: i64) -> Result<String>;
    async fn read_crop(&self, path: &std::path::Path) -> Result<Vec<u8>>;
    /// Remove crop directories older than `cutoff_ms` (by recorded capture
    /// time, with an mtime fallback). Returns the number removed.
    async fn prune_crops(&self, cutoff_ms: i64) -> Result<usize>;
    /// Remove full-frame files (and their sidecars) older than `cutoff_ms`.
    async fn prune_frames(&self, cutoff_ms: i64) -> Result<usize>;
    /// Delete one stored original. Implementations must refuse paths outside
    /// `frames/` that do not match `<run_id>.png`, and must refuse unsafe ids.
    async fn remove_original(&self, run_id: &str, path: &std::path::Path) -> Result<bool>;
    /// Remove local vector records older than `cutoff_ms` for `collection`.
    async fn prune_vectors(&self, collection: &str, cutoff_ms: i64) -> Result<usize>;
}

/// Shared cross-process store for capture descriptions (the Timeline edits
/// captions and the daemon's caption job writes AI captions to the same file).
#[async_trait]
pub trait DescriptionStore: Send + Sync {
    /// Run ids that already have a description (user or AI).
    async fn known_run_ids(&self) -> Result<HashSet<String>>;
    /// Store one AI caption. Returns false when a description already exists
    /// (especially a user edit); existing entries are never overwritten.
    async fn save_ai_caption(&self, run_id: &str, description: &str) -> Result<bool>;
}
