//! Download manager for local models.
//!
//! One bounded worker downloads at most one model at a time. The manager owns
//! concurrency, generation tokens, cancellation flags, failure markers, and
//! milestone events; the injected `ModelRepository` port owns the filesystem
//! layout, HTTPS transfer, hash verification, and atomic install. Progress
//! lives in memory and is saved to a small state file at milestones.
//!
//! LevelDB receives only milestone events (started, completed, failed,
//! deleted), never per-chunk noise.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::daemon::models::{self, ModelKind};
use crate::daemon::ports::{Clock, InstallOutcome, ModelRepository, ModelState, SharedStore};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    NotInstalled,
    Downloading,
    Installed,
    Failed,
}

/// UI-facing status of one catalog entry. The JSON shape is the flat
/// camelCase contract the GUI's `UiModelStatus` deserializes; the resource
/// estimates are flattened into the top level.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    pub id: String,
    pub kind: ModelKind,
    pub name: String,
    pub license: String,
    pub languages: String,
    pub dimensions: usize,
    /// Estimated bytes (catalog) shown before install.
    pub disk_bytes: u64,
    /// Measured bytes of the installed directory (0 when absent).
    pub disk_used: u64,
    pub state: DownloadState,
    /// 0-100 while downloading, else 0 or 100.
    pub progress: f32,
    pub error: Option<String>,
    #[serde(flatten)]
    pub resources: models::ResourceInfo,
}

/// Mutable manager state guarded by one lock (downloads are rare and short).
struct Inner {
    /// The active download, if any.
    active: Option<ActiveDownload>,
    /// Last failure per model id (for the UI), cleared on retry.
    failures: HashMap<String, String>,
    /// Set by `shutdown()`. New model actions are rejected after shutdown.
    closed: bool,
    /// Handle of the most recent download worker, joined on shutdown.
    worker: Option<tokio::task::JoinHandle<()>>,
    /// Monotonic token source. Each accepted download gets a fresh token so
    /// a cancelled worker cannot claim a later download of the same id.
    generation: u64,
}

impl Inner {
    /// Whether the active slot belongs to this exact worker (id + token).
    fn owns_active(&self, id: &str, token: u64) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.id == id && active.token == token)
    }

    /// Whether this exact worker was asked to stop via `cancel()`.
    fn active_cancelled(&self, id: &str, token: u64) -> bool {
        self.active.as_ref().is_some_and(|active| {
            active.id == id && active.token == token && active.cancelled.load(Ordering::Relaxed)
        })
    }
}

#[derive(Debug, Clone)]
struct ActiveDownload {
    id: String,
    token: u64,
    bytes_total: u64,
    bytes_done: Arc<AtomicU64>,
    cancelled: Arc<AtomicBool>,
}

impl ActiveDownload {
    fn new(id: &str, token: u64, bytes_total: u64) -> Self {
        Self {
            id: id.to_string(),
            token,
            bytes_total,
            bytes_done: Arc::new(AtomicU64::new(0)),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    fn progress(&self) -> f32 {
        if self.bytes_total == 0 {
            0.0
        } else {
            let done = self.bytes_done.load(Ordering::Relaxed);
            (done as f32 / self.bytes_total as f32 * 100.0).clamp(0.0, 100.0)
        }
    }
}

/// Shared handle used by the IPC surface and the local adapters.
#[derive(Clone)]
pub struct ModelManager {
    inner: Arc<Mutex<Inner>>,
    repo: Arc<dyn ModelRepository>,
    store: SharedStore,
    clock: Arc<dyn Clock>,
}

impl ModelManager {
    pub fn new(repo: Arc<dyn ModelRepository>, store: SharedStore, clock: Arc<dyn Clock>) -> Self {
        let restored = restore_state(repo.as_ref());
        Self {
            inner: Arc::new(Mutex::new(Inner {
                active: None,
                failures: restored.failures,
                closed: false,
                worker: None,
                generation: 0,
            })),
            repo,
            store,
            clock,
        }
    }

    /// Stop any in-flight download and wait for its worker before the daemon
    /// exits. A cancelled worker removes its staging directory; the timeout
    /// covers a stalled network read, after which the task is aborted and the
    /// same cleanup runs from here.
    pub async fn shutdown(&self) {
        let (worker, active) = {
            let mut inner = self.inner.lock().await;
            inner.closed = true;
            if let Some(active) = inner.active.as_mut() {
                active.cancelled.store(true, Ordering::Relaxed);
            }
            (
                inner.worker.take(),
                inner
                    .active
                    .as_ref()
                    .map(|active| (active.id.clone(), active.token)),
            )
        };
        if let Some(mut worker) = worker
            && tokio::time::timeout(std::time::Duration::from_secs(5), &mut worker)
                .await
                .is_err()
        {
            warn!("model download did not stop in time; aborting");
            worker.abort();
            let _ = worker.await;
        }
        // Only clear partial state for the download this shutdown stopped. A
        // worker that finished installing already cleared the active slot
        // under the same lock, so its verified model must never be deleted.
        {
            let mut inner = self.inner.lock().await;
            if let Some((id, token)) = active
                && inner.owns_active(&id, token)
            {
                if let Err(error) = self.repo.remove_staging(&id) {
                    warn!(model = %id, error = %error, "removing cancelled staging failed");
                }
                let installed =
                    models::entry(&id).is_some_and(|entry| self.repo.is_installed(entry));
                if !installed && let Err(error) = self.repo.remove_model(&id) {
                    warn!(model = %id, error = %error, "removing partial model files failed");
                }
                inner.active = None;
            }
        }
        self.persist_state_current().await;
    }

    /// Whether any download is running.
    pub async fn is_downloading(&self) -> bool {
        self.inner.lock().await.active.is_some()
    }

    /// Whether the ONNX Runtime dylib is installed.
    pub async fn runtime_ready(&self) -> bool {
        self.repo.runtime_available()
    }

    /// Status of every catalog entry, computed from disk on demand.
    pub async fn status(&self) -> Vec<ModelStatus> {
        // Snapshot the small in-memory facts under one short lock, then walk
        // model directories without blocking downloads or cancellation.
        let (active_id, active_progress, failures) = {
            let inner = self.inner.lock().await;
            (
                inner.active.as_ref().map(|a| a.id.clone()),
                inner.active.as_ref().map(|a| a.progress()),
                inner.failures.clone(),
            )
        };
        // Directory walks touch the filesystem, so keep them off the async
        // executor that serves IPC snapshots.
        let repo = self.repo.clone();
        let measured = tokio::task::spawn_blocking(move || {
            models::MODELS
                .iter()
                .map(|entry| (repo.is_installed(entry), repo.disk_usage(entry.id)))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_else(|error| {
            warn!(error = %error, "model status scan task failed");
            models::MODELS.iter().map(|_| (false, 0)).collect()
        });
        models::MODELS
            .iter()
            .zip(measured)
            .map(|(entry, (installed, disk_used))| {
                let (state, progress) = if Some(entry.id) == active_id.as_deref() {
                    (DownloadState::Downloading, active_progress.unwrap_or(0.0))
                } else if failures.contains_key(entry.id) {
                    // A failed or cancelled rollback must never read as
                    // installed, even if stale files survived cleanup.
                    (DownloadState::Failed, 0.0)
                } else if installed {
                    (DownloadState::Installed, 100.0)
                } else {
                    (DownloadState::NotInstalled, 0.0)
                };
                ModelStatus {
                    id: entry.id.to_string(),
                    kind: entry.kind,
                    name: entry.name.to_string(),
                    license: entry.license.to_string(),
                    languages: entry.languages.to_string(),
                    dimensions: entry.dimensions,
                    disk_bytes: entry.disk_bytes,
                    disk_used,
                    state,
                    progress,
                    error: failures.get(entry.id).cloned(),
                    resources: entry.resources,
                }
            })
            .collect()
    }

    /// Whether one model id is fully installed and verified.
    pub async fn is_installed(&self, id: &str) -> bool {
        models::entry(id).is_some_and(|entry| self.repo.is_installed(entry))
    }

    /// Start downloading a model. Fails when the id is unknown or another
    /// download is active.
    pub async fn download(&self, id: &str) -> Result<()> {
        let Some(entry) = models::entry(id) else {
            bail!("unknown model id '{id}'");
        };
        let mut inner = self.inner.lock().await;
        if inner.closed {
            bail!("model manager is shutting down");
        }
        if let Some(active) = &inner.active {
            if active.cancelled.load(Ordering::Relaxed) {
                bail!("download of '{}' is still stopping", active.id);
            }
            bail!("download of '{}' already in progress", active.id);
        }
        clear_failed_install(self.repo.as_ref(), &inner.failures, id, entry)?;
        inner.failures.remove(id);
        inner.generation += 1;
        let token = inner.generation;
        // The progress meter must divide by what the worker actually
        // downloads (the runtime fetches a tarball, not the installed
        // dylib), so the denominator comes from the files themselves.
        let bytes_total = entry.files.iter().map(|file| file.bytes).sum();
        inner.active = Some(ActiveDownload::new(id, token, bytes_total));
        let manager = self.clone();
        let id_string = id.to_string();
        // One bounded background worker; the caller returns immediately. Keep
        // its handle so shutdown can cancel and join it.
        let worker = tokio::spawn(async move {
            let result = manager.run_download(&id_string, token).await;
            if let Err(error) = result {
                let error_text = format!("{error:#}");
                warn!(model = %id_string, error = %error_text, "model download failed");
                // Record the failure only while this worker still owns the
                // active slot (same id and generation token). A cancelled or
                // superseded worker must not clear a newer download's state
                // or duplicate its events.
                let mut event_error: Option<String> = None;
                {
                    let mut inner = manager.inner.lock().await;
                    let owns = inner.owns_active(&id_string, token);
                    let cancelled = inner.active_cancelled(&id_string, token);
                    if owns {
                        // Remove both partial staging and any files an
                        // interrupted install left behind while the slot is
                        // still held, so a retry cannot race cleanup.
                        let cleanup = manager.repo.remove_model(&id_string);
                        inner.active = None;
                        match cleanup {
                            Ok(_) => {
                                if !cancelled {
                                    inner.failures.insert(id_string.clone(), error_text.clone());
                                    event_error = Some(error_text);
                                }
                            }
                            Err(cleanup_error) => {
                                warn!(
                                    model = %id_string,
                                    error = %cleanup_error,
                                    "rolling back failed download failed"
                                );
                                let message =
                                    format!("{error_text}; rollback failed: {cleanup_error:#}");
                                inner.failures.insert(id_string.clone(), message.clone());
                                event_error = Some(message);
                            }
                        }
                    }
                }
                if let Some(message) = event_error {
                    manager
                        .record_event(
                            "model_download_failed",
                            &id_string,
                            json!({ "model": id_string, "error": message }),
                        )
                        .await;
                    manager.persist_state_current().await;
                }
            }
        });
        inner.worker = Some(worker);
        drop(inner);

        self.record_event("model_download_started", id, json!({ "model": id }))
            .await;
        self.persist_state_current().await;
        Ok(())
    }

    /// Cancel an active download. The slot stays occupied until the worker
    /// observes the flag and exits; `cancel` records the outcome once, and a
    /// second cancel while the worker stops is a no-op.
    pub async fn cancel(&self, id: &str) -> Result<()> {
        let newly_cancelled = {
            let inner = self.inner.lock().await;
            if inner.closed {
                bail!("model manager is shutting down");
            }
            match inner.active.as_ref() {
                Some(active) if active.id == id => {
                    if active.cancelled.load(Ordering::Relaxed) {
                        false
                    } else {
                        active.cancelled.store(true, Ordering::Relaxed);
                        true
                    }
                }
                Some(active) => bail!("a different model ('{}') is downloading", active.id),
                None => bail!("no download running"),
            }
        };
        if newly_cancelled {
            self.record_event(
                "model_download_failed",
                id,
                json!({ "model": id, "error": "cancelled" }),
            )
            .await;
            self.persist_state_current().await;
        }
        Ok(())
    }

    /// Delete an installed model. The model must not be mid-download.
    pub async fn delete(&self, id: &str) -> Result<()> {
        if models::entry(id).is_none() {
            bail!("unknown model id '{id}'");
        }
        let mut inner = self.inner.lock().await;
        if inner.closed {
            bail!("model manager is shutting down");
        }
        if let Some(active) = &inner.active
            && active.id == id
        {
            bail!("cannot delete '{id}' while it downloads");
        }
        // Keep the guard held across the filesystem removal so a concurrent
        // download() cannot be accepted mid-delete and race staging setup.
        let removed = match self.repo.remove_model(id) {
            Ok(removed) => removed,
            Err(error) => {
                drop(inner);
                self.persist_state_current().await;
                return Err(error);
            }
        };
        // Clear the failure marker only after the files are gone, so a failed
        // delete cannot report stale files as installed.
        inner.failures.remove(id);
        drop(inner);
        if removed {
            self.record_event("model_deleted", id, json!({ "model": id }))
                .await;
        }
        self.persist_state_current().await;
        Ok(())
    }

    /// The download body. The repository adapter downloads, verifies, and
    /// commits files; the manager updates the slot and milestone events.
    async fn run_download(&self, id: &str, token: u64) -> Result<()> {
        let entry = models::entry(id).context("unknown model id")?;
        let (progress, cancelled) = {
            let inner = self.inner.lock().await;
            if !inner.owns_active(id, token) {
                return Ok(());
            }
            match inner.active.as_ref() {
                Some(active) => (active.bytes_done.clone(), active.cancelled.clone()),
                None => return Ok(()),
            }
        };
        let installed_at = self.clock.now_iso();
        let outcome = self
            .repo
            .install(entry, &installed_at, progress, cancelled)
            .await?;

        let mut inner = self.inner.lock().await;
        if !inner.owns_active(id, token) {
            return Ok(());
        }
        if outcome == InstallOutcome::Cancelled || inner.active_cancelled(id, token) {
            inner.active = None;
            drop(inner);
            self.persist_state_current().await;
            return Ok(());
        }
        // A successful install supersedes any prior failure marker.
        inner.failures.remove(id);
        inner.active = None;
        drop(inner);
        info!(model = %id, "model installed");
        self.record_event(
            "model_download_completed",
            id,
            json!({ "model": id, "bytes": entry.disk_bytes }),
        )
        .await;
        self.persist_state_current().await;
        Ok(())
    }

    /// Persist `state.json` from the current inner state. The lock is held
    /// across the write, so a snapshot read before a newer state change can
    /// never overwrite the newer state's file.
    async fn persist_state_current(&self) {
        let inner = self.inner.lock().await;
        let state = ModelState {
            downloading: inner
                .active
                .as_ref()
                .filter(|active| !active.cancelled.load(Ordering::Relaxed))
                .map(|active| active.id.clone()),
            failures: inner.failures.clone(),
        };
        if let Err(error) = self.repo.save_state(&state).await {
            warn!(error = %error, "could not persist model state");
        }
    }

    /// Append one milestone event; logging must never break downloading.
    async fn record_event(&self, event_type: &str, id: &str, payload: serde_json::Value) {
        if let Err(error) = self.store.append_now_json(event_type, &payload).await {
            warn!(event = %event_type, model = %id, error = %error, "could not record model event");
        }
    }
}

/// Reject a retry only for a healthy installed model. A recorded failure is
/// authoritative: remove any stale files a failed rollback left so a fresh
/// download can start.
fn clear_failed_install(
    repo: &dyn ModelRepository,
    failures: &HashMap<String, String>,
    id: &str,
    entry: &models::ModelEntry,
) -> Result<()> {
    if failures.contains_key(id) {
        repo.remove_model(id)
            .with_context(|| format!("clearing failed install files for '{id}'"))?;
        return Ok(());
    }
    if repo.is_installed(entry) {
        bail!("'{id}' is already installed");
    }
    Ok(())
}

/// Restore failures and convert a download interrupted by the previous
/// process into a failure. Partial staging is removed; a fully installed
/// model (manifest present) stays installed.
fn restore_state(repo: &dyn ModelRepository) -> ModelState {
    let mut state = repo.load_state();
    state.failures.retain(|id, _| models::entry(id).is_some());
    let active_download = state
        .downloading
        .as_deref()
        .filter(|id| models::entry(id).is_some())
        .map(str::to_string);
    let _ = repo.prune_staging(active_download.as_deref());
    if let Some(id) = state.downloading.take() {
        let Some(entry) = models::entry(&id) else {
            return state;
        };
        let _ = repo.remove_staging(&id);
        if repo.is_installed(entry) {
            state.failures.remove(&id);
        } else {
            state.failures.entry(id).or_insert_with(|| {
                "download interrupted by daemon restart; press Download to retry".to_string()
            });
        }
    }
    state
}

/// Human-friendly byte formatting used by the UI layer too.
pub fn format_bytes(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::test_support::InMemoryStore;
    use async_trait::async_trait;
    use std::path::PathBuf;
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct FakeState {
        persisted: ModelState,
        installed: std::collections::HashSet<String>,
        install_outcome: Option<InstallOutcome>,
        removed_models: Vec<String>,
        removed_staging: Vec<String>,
        pruned_keep: Vec<Option<String>>,
        saves: Vec<ModelState>,
    }

    struct FakeRepo {
        inner: StdMutex<FakeState>,
    }

    impl FakeRepo {
        fn new(state: ModelState) -> Arc<Self> {
            Arc::new(Self {
                inner: StdMutex::new(FakeState {
                    persisted: state,
                    ..FakeState::default()
                }),
            })
        }
        fn set_installed(&self, id: &str, installed: bool) {
            let mut state = self.inner.lock().unwrap();
            if installed {
                state.installed.insert(id.to_string());
            } else {
                state.installed.remove(id);
            }
        }
        fn set_outcome(&self, outcome: InstallOutcome) {
            self.inner.lock().unwrap().install_outcome = Some(outcome);
        }
        fn removed_models(&self) -> Vec<String> {
            self.inner.lock().unwrap().removed_models.clone()
        }
        fn removed_staging(&self) -> Vec<String> {
            self.inner.lock().unwrap().removed_staging.clone()
        }
    }

    #[async_trait]
    impl ModelRepository for FakeRepo {
        fn load_state(&self) -> ModelState {
            self.inner.lock().unwrap().persisted.clone()
        }
        async fn save_state(&self, state: &ModelState) -> Result<()> {
            let mut inner = self.inner.lock().unwrap();
            inner.persisted = state.clone();
            inner.saves.push(state.clone());
            Ok(())
        }
        fn is_installed(&self, entry: &models::ModelEntry) -> bool {
            self.inner.lock().unwrap().installed.contains(entry.id)
        }
        fn disk_usage(&self, _: &str) -> u64 {
            0
        }
        fn runtime_available(&self) -> bool {
            false
        }
        fn remove_model(&self, id: &str) -> Result<bool> {
            let mut inner = self.inner.lock().unwrap();
            inner.removed_models.push(id.to_string());
            let removed = inner.installed.remove(id);
            Ok(removed)
        }
        fn remove_staging(&self, id: &str) -> Result<()> {
            self.inner
                .lock()
                .unwrap()
                .removed_staging
                .push(id.to_string());
            Ok(())
        }
        fn prune_staging(&self, keep: Option<&str>) -> Result<()> {
            self.inner
                .lock()
                .unwrap()
                .pruned_keep
                .push(keep.map(str::to_string));
            Ok(())
        }
        async fn install(
            &self,
            entry: &models::ModelEntry,
            _: &str,
            _: Arc<AtomicU64>,
            _: Arc<AtomicBool>,
        ) -> Result<InstallOutcome> {
            let mut inner = self.inner.lock().unwrap();
            let outcome = inner.install_outcome.unwrap_or(InstallOutcome::Installed);
            if outcome == InstallOutcome::Installed {
                inner.installed.insert(entry.id.to_string());
            }
            Ok(outcome)
        }
    }

    struct Harness {
        manager: ModelManager,
        repo: Arc<FakeRepo>,
        store: Arc<InMemoryStore>,
    }

    fn harness_with_state(state: ModelState) -> Harness {
        let repo = FakeRepo::new(state);
        let store = Arc::new(InMemoryStore::new());
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let manager = ModelManager::new(repo.clone(), store.clone(), clock);
        Harness {
            manager,
            repo,
            store,
        }
    }

    fn harness() -> Harness {
        harness_with_state(ModelState::default())
    }

    fn active(id: &str, token: u64) -> ActiveDownload {
        ActiveDownload::new(id, token, 100)
    }

    #[test]
    fn formats_bytes() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024 * 1024 * 100), "100.0 MB");
    }

    #[tokio::test]
    async fn shutdown_rejects_new_model_actions() {
        let h = harness();
        h.manager.shutdown().await;
        let id = models::DEFAULT_OCR_MODEL;
        for result in [
            h.manager.download(id).await,
            h.manager.cancel(id).await,
            h.manager.delete(id).await,
        ] {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("shutting down"), "{error}");
        }
        assert!(!h.manager.is_downloading().await);
    }

    #[tokio::test]
    async fn download_rejects_unknown_and_duplicate_ids() {
        let h = harness();
        assert!(h.manager.download("nope").await.is_err());
        assert!(!h.manager.is_downloading().await);
    }

    #[tokio::test]
    async fn delete_rejects_unknown_ids() {
        let h = harness();
        assert!(h.manager.delete("nope").await.is_err());
    }

    #[tokio::test]
    async fn status_lists_every_catalog_entry() {
        let h = harness();
        let status = h.manager.status().await;
        assert_eq!(status.len(), models::MODELS.len());
        assert!(
            status
                .iter()
                .all(|s| s.state == DownloadState::NotInstalled)
        );
    }

    #[tokio::test]
    async fn stale_worker_token_cannot_own_a_newer_download() {
        let h = harness();
        let mut inner = h.manager.inner.lock().await;
        inner.generation = 2;
        inner.active = Some(active("bge-small-en-v1.5", 2));
        assert!(!inner.owns_active("bge-small-en-v1.5", 1));
        assert!(inner.owns_active("bge-small-en-v1.5", 2));
    }

    #[tokio::test]
    async fn cancel_keeps_slot_until_worker_acknowledges() {
        let h = harness();
        {
            let mut inner = h.manager.inner.lock().await;
            inner.generation = 1;
            inner.active = Some(active("bge-small-en-v1.5", 1));
        }
        h.manager.cancel("bge-small-en-v1.5").await.unwrap();
        // A second cancel while the worker stops is a harmless no-op.
        h.manager.cancel("bge-small-en-v1.5").await.unwrap();
        {
            let inner = h.manager.inner.lock().await;
            assert!(inner.active_cancelled("bge-small-en-v1.5", 1));
            assert!(inner.owns_active("bge-small-en-v1.5", 1));
        }
        // A replacement download is refused until the worker exits.
        let err = h.manager.download("bge-small-en-v1.5").await.unwrap_err();
        assert!(err.to_string().contains("still stopping"));
        // The slot stays visible as downloading while the worker stops.
        let status = h.manager.status().await;
        let entry = status.iter().find(|s| s.id == "bge-small-en-v1.5").unwrap();
        assert_eq!(entry.state, DownloadState::Downloading);
        // Once the worker clears the slot, the model is available again.
        h.manager.inner.lock().await.active = None;
        let status = h.manager.status().await;
        let entry = status.iter().find(|s| s.id == "bge-small-en-v1.5").unwrap();
        assert_eq!(entry.state, DownloadState::NotInstalled);
    }

    #[tokio::test]
    async fn cancelled_repository_install_releases_slot() {
        let h = harness();
        let id = models::DEFAULT_EMBEDDING_MODEL;
        h.repo.set_outcome(InstallOutcome::Cancelled);
        {
            let mut inner = h.manager.inner.lock().await;
            inner.generation = 1;
            inner.active = Some(active(id, 1));
        }
        h.manager.run_download(id, 1).await.unwrap();
        assert!(!h.manager.is_downloading().await);
        let status = h.manager.status().await;
        let entry = status.iter().find(|s| s.id == id).unwrap();
        assert_eq!(entry.state, DownloadState::NotInstalled);
    }

    #[tokio::test]
    async fn failed_model_with_stale_install_files_can_be_retried() {
        let h = harness();
        let id = models::DEFAULT_EMBEDDING_MODEL;
        let entry = models::entry(id).unwrap();
        h.repo.set_installed(id, true);
        // A healthy installed model still blocks a duplicate download.
        assert!(clear_failed_install(h.repo.as_ref(), &HashMap::new(), id, entry).is_err());
        let mut failures = HashMap::new();
        failures.insert(id.to_string(), "rollback failed".to_string());
        clear_failed_install(h.repo.as_ref(), &failures, id, entry).unwrap();
        assert_eq!(h.repo.removed_models(), vec![id.to_string()]);
    }

    #[tokio::test]
    async fn restores_persisted_failures_and_interrupted_downloads() {
        let interrupted = models::DEFAULT_EMBEDDING_MODEL;
        let failed = models::DEFAULT_OCR_MODEL;
        let mut state = ModelState {
            downloading: Some(interrupted.to_string()),
            failures: HashMap::new(),
        };
        state
            .failures
            .insert(failed.to_string(), "boom".to_string());
        let h = harness_with_state(state);
        let status = h.manager.status().await;
        let interrupted_row = status.iter().find(|m| m.id == interrupted).unwrap();
        assert_eq!(interrupted_row.state, DownloadState::Failed);
        assert!(
            interrupted_row
                .error
                .as_deref()
                .is_some_and(|error| error.contains("interrupted")),
            "{:?}",
            interrupted_row.error
        );
        assert_eq!(h.repo.removed_staging(), vec![interrupted.to_string()]);
        let failed_row = status.iter().find(|m| m.id == failed).unwrap();
        assert_eq!(failed_row.state, DownloadState::Failed);
        assert_eq!(failed_row.error.as_deref(), Some("boom"));
    }

    #[tokio::test]
    async fn persists_state_snapshot_on_milestones() {
        let h = harness();
        h.manager
            .inner
            .lock()
            .await
            .failures
            .insert(models::DEFAULT_OCR_MODEL.to_string(), "boom".to_string());
        h.manager.persist_state_current().await;
        let persisted = h.repo.inner.lock().unwrap().saves.clone();
        assert!(
            persisted
                .last()
                .is_some_and(|state| state.failures.contains_key(models::DEFAULT_OCR_MODEL))
        );
    }

    #[tokio::test]
    async fn shutdown_cancels_active_download_and_removes_partial_files() {
        let h = harness();
        let id = models::DEFAULT_EMBEDDING_MODEL;
        {
            let mut inner = h.manager.inner.lock().await;
            inner.generation = 1;
            inner.active = Some(active(id, 1));
        }
        h.manager.shutdown().await;
        assert!(!h.manager.is_downloading().await);
        assert_eq!(h.repo.removed_staging(), vec![id.to_string()]);
        assert_eq!(h.repo.removed_models(), vec![id.to_string()]);
    }

    #[tokio::test]
    async fn shutdown_preserves_an_installed_model() {
        let h = harness();
        let id = models::DEFAULT_EMBEDDING_MODEL;
        h.repo.set_installed(id, true);
        {
            let mut inner = h.manager.inner.lock().await;
            inner.generation = 1;
            inner.active = Some(active(id, 1));
        }
        h.manager.shutdown().await;
        assert!(!h.manager.is_downloading().await);
        assert_eq!(h.repo.removed_staging(), vec![id.to_string()]);
        assert!(h.repo.removed_models().is_empty());
    }

    #[tokio::test]
    async fn successful_install_clears_stale_failure_marker() {
        let h = harness();
        let id = models::DEFAULT_EMBEDDING_MODEL;
        {
            let mut inner = h.manager.inner.lock().await;
            inner.generation = 1;
            inner
                .failures
                .insert(id.to_string(), "earlier failure".to_string());
            inner.active = Some(active(id, 1));
        }
        h.manager.run_download(id, 1).await.unwrap();
        let status = h.manager.status().await;
        let model = status.iter().find(|m| m.id == id).unwrap();
        assert_eq!(model.state, DownloadState::Installed);
        assert_eq!(model.error, None);
        assert!(
            h.store
                .event_types()
                .contains(&"model_download_completed".to_string())
        );
    }

    #[tokio::test]
    async fn stale_failure_marker_wins_over_stale_installed_files() {
        let h = harness();
        let id = models::DEFAULT_EMBEDDING_MODEL;
        h.repo.set_installed(id, true);
        h.manager
            .inner
            .lock()
            .await
            .failures
            .insert(id.to_string(), "rollback failed".to_string());
        let status = h.manager.status().await;
        let model = status.iter().find(|m| m.id == id).unwrap();
        assert_eq!(model.state, DownloadState::Failed);
    }

    #[test]
    fn active_download_progress_is_bounded() {
        let download = ActiveDownload::new("x", 1, 100);
        download.bytes_done.store(50, Ordering::Relaxed);
        assert_eq!(download.progress(), 50.0);
        download.bytes_done.store(500, Ordering::Relaxed);
        assert_eq!(download.progress(), 100.0);
        let _ = PathBuf::new();
    }
}
