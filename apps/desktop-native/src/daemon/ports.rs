//! Ports owned by the daemon core.
//!
//! Adapters (LevelDB, filesystem, HTTP, Hyprland, the process environment)
//! implement these traits. The core use cases depend only on the traits and
//! receive the implementations from the composition root.

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64},
    },
};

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
    /// Read-only models.dev metadata (cached refresh + bundled seed).
    pub metadata: std::sync::Arc<dyn ModelMetadata>,
    /// Optional PostgreSQL run projection. The adapter reads the live config
    /// and stays a no-op when no database URI is configured.
    pub runs: std::sync::Arc<dyn RunSink>,
    /// Screenshot capture (grim or another configured command).
    pub screenshots: std::sync::Arc<dyn ScreenCapture>,
    /// Crop PNG encoder.
    pub images: std::sync::Arc<dyn ImageEncoder>,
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

/// Event-log lifecycle: open, seed read caches once, flush, and close.
#[async_trait]
pub trait EventLifecycle: Send + Sync {
    async fn init(&self) -> Result<()>;
    async fn seed_tail(&self, events: Vec<Value>) -> Result<()>;
    async fn seed_activity(&self, tracker: ActivityTracker);
    async fn flush(&self) -> Result<()>;
    async fn close(&self) -> Result<()>;
}

/// Append-only event writes. Use cases that only record events depend on this
/// role instead of the full log.
#[async_trait]
pub trait EventAppend: Send + Sync {
    async fn append_json(
        &self,
        event_type: &str,
        timestamp_ms: i64,
        payload: &Value,
    ) -> Result<u64>;
    async fn append_now_json(&self, event_type: &str, payload: &Value) -> Result<u64>;
}

/// Bounded recent-event tail for snapshots and jobs.
#[async_trait]
pub trait EventTail: Send + Sync {
    async fn recent_events(&self, limit: usize) -> Vec<Value>;
}

/// Rolling 24-hour activity aggregation.
#[async_trait]
pub trait ActivityView: Send + Sync {
    async fn activity(&self, now_ms: i64, running_now: bool) -> ActivityWindow;
}

/// Retention pruning of old events.
#[async_trait]
pub trait RetentionPrune: Send + Sync {
    async fn prune_before(&self, cutoff_ms: i64) -> Result<usize>;
}

/// Full event-log port composed of its role interfaces. Adapters implement the
/// role traits; the blanket impl lets callers hold `Arc<dyn EventLog>` while use
/// cases depend only on the narrower roles they need.
pub trait EventLog:
    EventLifecycle + EventAppend + EventTail + ActivityView + RetentionPrune + Send + Sync
{
}

impl<T> EventLog for T where
    T: EventLifecycle
        + EventAppend
        + EventTail
        + ActivityView
        + RetentionPrune
        + Send
        + Sync
        + ?Sized
{
}

/// RGBA-to-PNG encoding for changed-region crops. Keeps image codecs behind
/// an adapter so the core only handles pixel buffers.
pub trait ImageEncoder: Send + Sync {
    fn encode_png(&self, rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>>;
}

/// Screenshot capture for the focused region (or the full output).
#[async_trait]
pub trait ScreenCapture: Send + Sync {
    async fn capture(
        &self,
        region: Option<crate::daemon::capture::CaptureRegion>,
    ) -> Result<crate::daemon::capture::CaptureResult>;

    /// Replace the command and timeout after a config reload. The default is
    /// a no-op so a test adapter needs no configuration. Reloads are
    /// infallible so the pipeline never mutates halfway through a reload.
    fn reload_config(&self, _cfg: &crate::daemon::config::Config) {}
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

/// Current focused window from the compositor.
#[async_trait]
pub trait FocusQuery: Send + Sync {
    async fn current(&self) -> Result<Option<crate::daemon::focus::FocusInfo>>;
}

/// Window skip policy evaluation.
pub trait SkipPolicy: Send + Sync {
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
}

/// Extra process/window context for the focused window. The defaults are
/// empty, so a test adapter needs no process inspection.
pub trait WindowContextSource: Send + Sync {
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
}

/// Wake-up stream for smart capture plus the listener task that feeds it.
/// The default has no event source, so capture falls back to the heartbeat.
pub trait FocusTriggers: Send + Sync {
    fn triggers(&self) -> Option<TriggerStream> {
        None
    }
}

/// Reload config-derived skip rules. The default is a no-op so a test adapter
/// can ignore reloads.
pub trait FocusConfig: Send + Sync {
    fn reload_config(&self, _cfg: &crate::daemon::config::Config) -> Result<()> {
        Ok(())
    }
}

/// Composite focus source used by the capture loop. Use cases that only need
/// skip decisions depend on [`SkipPolicy`] instead.
pub trait FocusSource:
    FocusQuery + SkipPolicy + WindowContextSource + FocusTriggers + FocusConfig + Send + Sync
{
}

impl<T> FocusSource for T where
    T: FocusQuery
        + SkipPolicy
        + WindowContextSource
        + FocusTriggers
        + FocusConfig
        + Send
        + Sync
        + ?Sized
{
}

/// A compositor event stream that wakes smart capture. The pipeline owns the
/// task and aborts it on reload or shutdown.
pub struct TriggerStream {
    pub receiver: tokio::sync::mpsc::Receiver<()>,
    pub task: Option<tokio::task::JoinHandle<()>>,
}

/// Persisted local-model state: the active download id and last failure per
/// catalog id. Written atomically by the model repository adapter.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ModelState {
    #[serde(default)]
    pub downloading: Option<String>,
    #[serde(default)]
    pub failures: HashMap<String, String>,
}

/// Result of one download-and-install attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    /// Every file verified, committed, and the manifest was written.
    Installed,
    /// Cancellation won; staged and partial files were removed.
    Cancelled,
}

/// Read-only models.dev metadata lookup. Adapters combine the bundled seed
/// with refreshed cache files under the data directory; core provider logic
/// sees only parsed catalog types.
pub trait ModelMetadata: Send + Sync {
    /// Provider index (cached refresh preferred over the bundled seed).
    fn index(&self) -> crate::daemon::models_dev::CatalogIndex;
    /// One provider document, or `None` when unknown.
    fn provider(&self, provider_id: &str) -> Option<Arc<crate::daemon::models_dev::ProviderDoc>>;
    /// Whether the provider id is present in the index or a cached shard.
    fn provider_known(&self, provider_id: &str) -> bool;
}

/// Local model files and download transport. The manager owns concurrency,
/// cancellation tokens, and milestone events; the adapter owns HTTP,
/// staging, hash verification, atomic install, and on-disk layout.
#[async_trait]
pub trait ModelRepository: Send + Sync {
    /// Load the persisted state file, or an empty state when absent/invalid.
    fn load_state(&self) -> ModelState;
    /// Atomically replace the persisted state file with owner-only permissions.
    async fn save_state(&self, state: &ModelState) -> Result<()>;
    /// Whether every catalog file is installed and its manifest matches.
    fn is_installed(&self, entry: &crate::daemon::models::ModelEntry) -> bool;
    /// Measured bytes used by one installed model directory.
    fn disk_usage(&self, id: &str) -> u64;
    /// Whether the ONNX Runtime shared library is installed.
    fn runtime_available(&self) -> bool;
    /// Remove one model directory and its staging directory. Returns whether
    /// anything was removed.
    fn remove_model(&self, id: &str) -> Result<bool>;
    /// Remove the staging directory for one model id.
    fn remove_staging(&self, id: &str) -> Result<()>;
    /// Remove every staging directory except `keep`.
    fn prune_staging(&self, keep: Option<&str>) -> Result<()>;
    /// Download, verify, and atomically install one model. `progress` counts
    /// verified bytes; `cancelled` is checked between chunks and before commit.
    async fn install(
        &self,
        entry: &crate::daemon::models::ModelEntry,
        installed_at: &str,
        progress: Arc<AtomicU64>,
        cancelled: Arc<AtomicBool>,
    ) -> Result<InstallOutcome>;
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
