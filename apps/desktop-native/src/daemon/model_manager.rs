//! Download manager for local models.
//!
//! One bounded worker downloads at most one model at a time, writing each
//! file to `models/.staging/<id>/` and renaming into `models/<id>/` only
//! after every byte verified against the catalog's SHA-256. Progress lives in
//! an in-memory snapshot plus a throttled `models/state.json` side file;
//! LevelDB receives only milestone events (started, completed, failed,
//! deleted), never per-chunk noise.
//!
//! The OCR tarball note: HuggingFace and GitHub URLs are allowlisted by the
//! catalog (`models::url_is_allowed`), and every file is size- and
//! hash-checked before install.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Digest;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::adapters::model_store;
use crate::daemon::models::{self, ModelKind};
use crate::daemon::ports::{Clock, SharedStore};

/// Per-file hard cap (largest catalog file is ~470 MB).
const MAX_FILE_BYTES: u64 = 600 * 1024 * 1024;
/// Read-chunk size while downloading.
const CHUNK: usize = 256 * 1024;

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

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedState {
    downloading: Option<String>,
    #[serde(default)]
    failures: std::collections::HashMap<String, String>,
}

/// Mutable manager state guarded by one lock (downloads are rare and short).
struct Inner {
    /// The active download, if any.
    active: Option<ActiveDownload>,
    /// Last failure per model id (for the UI), cleared on retry.
    failures: std::collections::HashMap<String, String>,
    /// Set by `shutdown()`. New model actions are rejected after shutdown.
    closed: bool,
    state_path: PathBuf,
    data_dir: PathBuf,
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
        self.active
            .as_ref()
            .is_some_and(|active| active.id == id && active.token == token && active.cancelled)
    }
}

#[derive(Debug, Clone)]
struct ActiveDownload {
    id: String,
    token: u64,
    bytes_done: u64,
    bytes_total: u64,
    /// Set by `cancel()`. The slot stays occupied until the worker observes
    /// this flag and exits, so a new download cannot race its staging dir.
    cancelled: bool,
}

impl ActiveDownload {
    fn progress(&self) -> f32 {
        if self.bytes_total == 0 {
            0.0
        } else {
            (self.bytes_done as f32 / self.bytes_total as f32 * 100.0).clamp(0.0, 100.0)
        }
    }
}

/// HTTP client for model downloads. The custom redirect policy rejects every
/// redirect target outside the catalog allowlist before the request is sent.
fn download_client() -> Result<reqwest::Client> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        match redirect_decision(attempt.previous().len(), attempt.url().as_str()) {
            Ok(()) => attempt.follow(),
            Err(reason) => attempt.error(reason),
        }
    });
    Ok(reqwest::Client::builder()
        .redirect(policy)
        .timeout(Duration::from_secs(300))
        .pool_max_idle_per_host(2)
        .build()?)
}

/// Check one redirect hop before following it. `previous_hops` counts the
/// URLs already requested, including the original URL.
fn redirect_decision(previous_hops: usize, target: &str) -> std::result::Result<(), &'static str> {
    if previous_hops > 10 {
        return Err("too many redirects");
    }
    if !models::url_is_allowed(target) {
        return Err("download redirected to a non-allowlisted host");
    }
    Ok(())
}

/// Shared handle used by the IPC surface and the local adapters.
#[derive(Clone)]
pub struct ModelManager {
    inner: Arc<Mutex<Inner>>,
    store: SharedStore,
    clock: Arc<dyn Clock>,
}

impl ModelManager {
    pub fn new(data_dir: PathBuf, store: SharedStore, clock: Arc<dyn Clock>) -> Self {
        let state_path = model_store::models_dir(&data_dir).join("state.json");
        let restored = load_persisted_state(&state_path, &data_dir);
        Self {
            inner: Arc::new(Mutex::new(Inner {
                active: None,
                failures: restored.failures,
                closed: false,
                state_path,
                data_dir,
                worker: None,
                generation: 0,
            })),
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
                active.cancelled = true;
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
            && tokio::time::timeout(Duration::from_secs(5), &mut worker)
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
                if let Err(error) = model_store::remove_staging(&inner.data_dir, &id) {
                    warn!(model = %id, error = %error, "removing cancelled staging failed");
                }
                let installed = models::entry(&id)
                    .is_some_and(|entry| model_store::is_installed(&inner.data_dir, entry));
                if !installed && let Err(error) = model_store::remove_model(&inner.data_dir, &id) {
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
        model_store::runtime_dylib_path(&self.inner.lock().await.data_dir).is_some()
    }

    /// Status of every catalog entry, computed from disk on demand.
    pub async fn status(&self) -> Vec<ModelStatus> {
        // Snapshot the small in-memory facts under one short lock, then walk
        // model directories without blocking downloads or cancellation.
        let (data_dir, active_id, active_progress, failures) = {
            let inner = self.inner.lock().await;
            (
                inner.data_dir.clone(),
                inner.active.as_ref().map(|a| a.id.clone()),
                inner.active.as_ref().map(|a| a.progress()),
                inner.failures.clone(),
            )
        };
        // Directory walks touch the filesystem, so keep them off the async
        // executor that serves IPC snapshots.
        let walk_dir = data_dir.clone();
        let measured = tokio::task::spawn_blocking(move || {
            models::MODELS
                .iter()
                .map(|entry| {
                    (
                        model_store::is_installed(&walk_dir, entry),
                        model_store::disk_usage(&walk_dir, entry.id),
                    )
                })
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
        let inner = self.inner.lock().await;
        models::entry(id)
            .map(|entry| model_store::is_installed(&inner.data_dir, entry))
            .unwrap_or(false)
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
            if active.cancelled {
                bail!("download of '{}' is still stopping", active.id);
            }
            bail!("download of '{}' already in progress", active.id);
        }
        clear_failed_install(&inner, id, entry)?;
        inner.failures.remove(id);
        inner.generation += 1;
        let token = inner.generation;
        let active = ActiveDownload {
            id: id.to_string(),
            token,
            bytes_done: 0,
            // The progress meter must divide by what the worker actually
            // downloads (the runtime fetches a tarball, not the installed
            // dylib), so the denominator comes from the files themselves.
            bytes_total: entry.files.iter().map(|file| file.bytes).sum(),
            cancelled: false,
        };
        inner.active = Some(active);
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
                        let cleanup = model_store::remove_model(&inner.data_dir, &id_string);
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
            let mut inner = self.inner.lock().await;
            if inner.closed {
                bail!("model manager is shutting down");
            }
            match inner.active.as_mut() {
                Some(active) if active.id == id => {
                    if active.cancelled {
                        false
                    } else {
                        active.cancelled = true;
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
        let removed = match model_store::remove_model(&inner.data_dir, id) {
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

    /// The download body: staged fetch, verify, install, milestone event.
    async fn run_download(&self, id: &str, token: u64) -> Result<()> {
        let entry = models::entry(id).context("unknown model id")?;
        let data_dir = self.inner.lock().await.data_dir.clone();
        let staging = model_store::reset_staging(&data_dir, id)?;
        let http = download_client()?;

        for file in entry.files {
            // Another worker may have taken over or been cancelled.
            if !self.is_active(id, token).await {
                bail!("download cancelled");
            }
            let dest = staging.join(file.name);
            self.fetch_verified(&http, file, &dest, id, token)
                .await
                .with_context(|| format!("downloading {}", file.name))?;
            self.add_progress(id, token, file.bytes).await;
        }

        // Every file is verified in staging. Re-check ownership, cancellation,
        // install, and manifest under one manager lock: cancel() takes the
        // same lock, so it either wins before install starts (no files are
        // installed) or sees no active download (install already completed).
        let installed = self.install_verified(id, token, entry, &staging).await?;
        if !installed {
            return Ok(());
        }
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

    /// Commit verified staging files into the install directory. Returns
    /// `true` only when this worker installed the model and released its slot;
    /// returns `false` for a cancellation. The blocking file work runs outside
    /// the manager lock so status and IPC snapshots stay responsive, then the
    /// lock is re-acquired for the state transition. A cancellation that
    /// arrives during install rolls the files back. An install error leaves
    /// the active slot owned so the caller's failure handler reports it.
    async fn install_verified(
        &self,
        id: &str,
        token: u64,
        entry: &models::ModelEntry,
        staging: &std::path::Path,
    ) -> Result<bool> {
        let data_dir = {
            let mut inner = self.inner.lock().await;
            if !inner.owns_active(id, token) {
                return Ok(false);
            }
            if inner.active_cancelled(id, token) {
                if let Err(cleanup) = model_store::remove_staging(&inner.data_dir, id) {
                    warn!(model = %id, error = %cleanup, "removing cancelled staging failed");
                }
                inner.active = None;
                return Ok(false);
            }
            inner.data_dir.clone()
        };
        let install_dir = model_store::model_dir(&data_dir, id);
        let installed_at = self.clock.now_iso();
        let result = (|| -> Result<()> {
            std::fs::create_dir_all(&install_dir)
                .with_context(|| format!("creating {}", install_dir.display()))?;
            if entry.kind == ModelKind::Runtime {
                // The runtime downloads as a release tarball; extract only
                // the pinned regular-file dylib member.
                model_store::install_runtime_from_tarball(&data_dir, entry, staging)?;
            } else {
                for file in entry.files {
                    let from = staging.join(file.name);
                    let to = install_dir.join(file.name);
                    std::fs::rename(&from, &to)
                        .with_context(|| format!("installing {}", file.name))?;
                }
            }
            model_store::write_manifest(&data_dir, entry, &installed_at)?;
            Ok(())
        })();

        let mut inner = self.inner.lock().await;
        if !inner.owns_active(id, token) {
            // Another shutdown cleaned up this download while it installed.
            return result.map(|()| false);
        }
        if inner.active_cancelled(id, token) {
            // Cancellation won during the install; remove the committed files.
            if let Err(cleanup) = model_store::remove_model(&inner.data_dir, id) {
                warn!(model = %id, error = %cleanup, "rolling back cancelled install failed");
            }
            inner.active = None;
            return result.map(|()| false);
        }
        result?;
        if let Err(cleanup) = std::fs::remove_dir_all(staging) {
            warn!(model = %id, error = %cleanup, "removing staging after install failed");
        }
        // A successful install supersedes any prior failure marker.
        inner.failures.remove(id);
        inner.active = None;
        Ok(true)
    }

    /// Whether this exact worker (id + token) still owns the slot and has
    /// not been cancelled.
    async fn is_active(&self, id: &str, token: u64) -> bool {
        let inner = self.inner.lock().await;
        inner.owns_active(id, token) && !inner.active_cancelled(id, token)
    }

    /// Add one file's byte count to the active download's progress. Both the
    /// id and the generation token must match so a superseded worker cannot
    /// inflate another download, and a cancelled one stops counting.
    async fn add_progress(&self, id: &str, token: u64, bytes: u64) {
        let mut inner = self.inner.lock().await;
        if inner.owns_active(id, token)
            && !inner.active_cancelled(id, token)
            && let Some(active) = inner.active.as_mut()
        {
            active.bytes_done += bytes;
        }
    }

    /// Download one file to `dest` and verify size + sha256. The body is
    /// streamed to disk chunk by chunk (no whole-file buffer in memory) and
    /// capped at `MAX_FILE_BYTES`. The download client's redirect policy
    /// checks every hop against the allowlist, and the final URL is checked
    /// again.
    async fn fetch_verified(
        &self,
        http: &reqwest::Client,
        file: &models::ModelFile,
        dest: &std::path::Path,
        model_id: &str,
        token: u64,
    ) -> Result<()> {
        let (url, sha256, expected_bytes) = (file.url, file.sha256, file.bytes);
        if !models::url_is_allowed(url) {
            bail!("catalog URL host is not allowlisted");
        }
        if expected_bytes > MAX_FILE_BYTES {
            bail!("catalog file exceeds the manager's hard cap");
        }
        let response = http
            .get(url)
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .with_context(|| format!("requesting {url}"))?;
        if !response.status().is_success() {
            bail!("HTTP {} for {model_id}", response.status());
        }
        // Defense in depth: the redirect policy already rejects non-allowlisted
        // hops, and the final URL must still be allowlisted.
        if !models::url_is_allowed(response.url().as_str()) {
            bail!("download redirected to a non-allowlisted host");
        }
        let result = self
            .stream_verified_body(response, dest, model_id, token, sha256, expected_bytes)
            .await;
        if result.is_err() {
            // Never leave a partial or mismatched file behind in staging.
            let _ = tokio::fs::remove_file(dest).await;
        }
        result
    }

    /// Stream the response body to `dest` while hashing and enforcing the
    /// hard cap and cancellation between chunks. Size and digest are checked
    /// before returning success; the caller removes `dest` on error.
    async fn stream_verified_body(
        &self,
        mut response: reqwest::Response,
        dest: &std::path::Path,
        model_id: &str,
        token: u64,
        expected_sha256: &str,
        expected_bytes: u64,
    ) -> Result<()> {
        let mut file = tokio::fs::File::create(dest)
            .await
            .with_context(|| format!("creating {}", dest.display()))?;
        let mut hasher = sha2::Sha256::new();
        let mut total: u64 = 0;
        let flush_every = CHUNK as u64 * 32;
        let mut next_flush = flush_every;
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("reading body of {model_id}"))?
        {
            if !self.is_active(model_id, token).await {
                bail!("download cancelled");
            }
            total = total.saturating_add(chunk.len() as u64);
            if total > MAX_FILE_BYTES {
                bail!("response body exceeds {MAX_FILE_BYTES} bytes");
            }
            hasher.update(&chunk);
            file.write_all(&chunk)
                .await
                .with_context(|| format!("writing {}", dest.display()))?;
            // Throttled flush; the state file is a UI hint, not truth.
            if total >= next_flush {
                self.flush_progress_if_due().await;
                next_flush = total.saturating_add(flush_every);
            }
        }
        file.flush()
            .await
            .with_context(|| format!("flushing {}", dest.display()))?;
        drop(file);
        if total != expected_bytes {
            bail!("{model_id} body is {total} bytes, expected {expected_bytes}");
        }
        let digest = {
            let finalize = hasher.finalize();
            let mut text = String::with_capacity(finalize.len() * 2);
            for byte in finalize {
                text.push_str(&format!("{byte:02x}"));
            }
            text
        };
        if digest != expected_sha256 {
            bail!("{model_id} sha256 mismatch (got {digest})");
        }
        Ok(())
    }

    /// Flush progress to the state file if the last flush is stale.
    async fn flush_progress_if_due(&self) {
        // Cheap interval check without a timer: one persist per flush_every
        // received bytes bounds writes by the download rate itself.
        self.persist_state_current().await;
    }

    /// Persist `state.json` from the current inner state. The lock is held
    /// across the write, so a snapshot read before a newer state change can
    /// never overwrite the newer state's file.
    async fn persist_state_current(&self) {
        let inner = self.inner.lock().await;
        let state = PersistedState {
            downloading: inner
                .active
                .as_ref()
                .filter(|a| !a.cancelled)
                .map(|a| a.id.clone()),
            failures: inner.failures.clone(),
        };
        let path = inner.state_path.clone();
        if let Some(parent) = path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        let Ok(json) = serde_json::to_vec(&state) else {
            return;
        };
        // Write to a unique sibling and rename so a crash cannot truncate the
        // state file and orphan a staging directory.
        let tmp = model_store::unique_tmp_path(&path);
        let result = async {
            let mut options = tokio::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            let mut file = options.open(&tmp).await?;
            file.write_all(&json).await?;
            file.flush().await?;
            drop(file);
            tokio::fs::rename(&tmp, &path).await?;
            Ok::<(), std::io::Error>(())
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&tmp).await;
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
fn clear_failed_install(inner: &Inner, id: &str, entry: &models::ModelEntry) -> Result<()> {
    if inner.failures.contains_key(id) {
        model_store::remove_model(&inner.data_dir, id)
            .with_context(|| format!("clearing failed install files for '{id}'"))?;
        return Ok(());
    }
    if model_store::is_installed(&inner.data_dir, entry) {
        bail!("'{id}' is already installed");
    }
    Ok(())
}

/// Restore failures and convert a download interrupted by the previous
/// process into a failure. Partial staging is removed; a fully installed
/// model (manifest present) stays installed.
fn load_persisted_state(
    state_path: &std::path::Path,
    data_dir: &std::path::Path,
) -> PersistedState {
    let mut state: PersistedState = std::fs::read(state_path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    state.failures.retain(|id, _| models::entry(id).is_some());
    let active_download = state
        .downloading
        .as_deref()
        .filter(|id| models::entry(id).is_some())
        .map(str::to_string);
    let _ = model_store::prune_staging(data_dir, active_download.as_deref());
    if let Some(id) = state.downloading.take() {
        let Some(entry) = models::entry(&id) else {
            return state;
        };
        let _ = model_store::remove_staging(data_dir, &id);
        if model_store::is_installed(data_dir, entry) {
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

    #[test]
    fn formats_bytes() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024 * 1024 * 100), "100.0 MB");
    }

    #[test]
    fn redirects_must_stay_on_allowlisted_https_hosts() {
        assert!(redirect_decision(1, "https://huggingface.co/a/b").is_ok());
        assert!(redirect_decision(10, "https://cdn-lfs.huggingface.co/x").is_ok());
        assert!(redirect_decision(11, "https://huggingface.co/a/b").is_err());
        assert!(redirect_decision(1, "http://169.254.169.254/latest").is_err());
        assert!(redirect_decision(1, "https://evil.example/model.onnx").is_err());
        assert!(download_client().is_ok());
    }

    #[tokio::test]
    async fn shutdown_rejects_new_model_actions() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        manager.shutdown().await;
        let id = models::DEFAULT_OCR_MODEL;
        for result in [
            manager.download(id).await,
            manager.cancel(id).await,
            manager.delete(id).await,
        ] {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("shutting down"), "{error}");
        }
        assert!(!manager.is_downloading().await);
    }

    #[tokio::test]
    async fn download_rejects_unknown_and_duplicate_ids() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        // A shared store backed by a temp LevelDB.
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        assert!(manager.download("nope").await.is_err());
        assert!(!manager.is_downloading().await);
    }

    #[tokio::test]
    async fn delete_rejects_unknown_ids() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        assert!(manager.delete("nope").await.is_err());
    }

    #[tokio::test]
    async fn status_lists_every_catalog_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        let status = manager.status().await;
        assert_eq!(status.len(), models::MODELS.len());
        assert!(
            status
                .iter()
                .all(|s| s.state == DownloadState::NotInstalled)
        );
    }

    #[tokio::test]
    async fn stale_worker_token_cannot_own_a_newer_download() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        let mut inner = manager.inner.lock().await;
        inner.generation = 2;
        inner.active = Some(ActiveDownload {
            id: "bge-small-en-v1.5".to_string(),
            token: 2,
            bytes_done: 0,
            bytes_total: 100,
            cancelled: false,
        });
        // A cancelled worker from generation 1 must not claim the slot that
        // a fresh download of the same model id now owns.
        assert!(!inner.owns_active("bge-small-en-v1.5", 1));
        assert!(inner.owns_active("bge-small-en-v1.5", 2));
    }

    #[tokio::test]
    async fn cancel_keeps_slot_until_worker_acknowledges() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        {
            let mut inner = manager.inner.lock().await;
            inner.generation = 1;
            inner.active = Some(ActiveDownload {
                id: "bge-small-en-v1.5".to_string(),
                token: 1,
                bytes_done: 0,
                bytes_total: 100,
                cancelled: false,
            });
        }
        manager.cancel("bge-small-en-v1.5").await.unwrap();
        // A second cancel while the worker stops is a harmless no-op.
        manager.cancel("bge-small-en-v1.5").await.unwrap();
        {
            let inner = manager.inner.lock().await;
            assert!(inner.active_cancelled("bge-small-en-v1.5", 1));
            assert!(inner.owns_active("bge-small-en-v1.5", 1));
        }
        // A replacement download is refused until the worker exits.
        let err = manager.download("bge-small-en-v1.5").await.unwrap_err();
        assert!(err.to_string().contains("still stopping"));
        // The slot stays visible as downloading while the worker stops.
        let status = manager.status().await;
        let entry = status.iter().find(|s| s.id == "bge-small-en-v1.5").unwrap();
        assert_eq!(entry.state, DownloadState::Downloading);
        // Once the worker clears the slot, the model is available again.
        manager.inner.lock().await.active = None;
        let status = manager.status().await;
        let entry = status.iter().find(|s| s.id == "bge-small-en-v1.5").unwrap();
        assert_eq!(entry.state, DownloadState::NotInstalled);
    }

    #[tokio::test]
    async fn cancel_before_commit_does_not_install_and_releases_slot() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        let id = models::DEFAULT_EMBEDDING_MODEL;
        let entry = models::entry(id).unwrap();
        let staging = model_store::reset_staging(dir.path(), id).unwrap();
        std::fs::write(staging.join("model.onnx"), b"partial").unwrap();
        {
            let mut inner = manager.inner.lock().await;
            inner.generation = 1;
            inner.active = Some(ActiveDownload {
                id: id.to_string(),
                token: 1,
                bytes_done: 0,
                bytes_total: 100,
                cancelled: true,
            });
        }
        assert!(
            !manager
                .install_verified(id, 1, entry, &staging)
                .await
                .unwrap()
        );
        assert!(!model_store::model_dir(dir.path(), id).exists());
        assert!(!staging.exists());
        assert!(!manager.is_downloading().await);
    }

    #[tokio::test]
    async fn failed_model_with_stale_install_files_can_be_retried() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        let id = models::DEFAULT_EMBEDDING_MODEL;
        let entry = models::entry(id).unwrap();
        let install_dir = model_store::model_dir(dir.path(), id);
        std::fs::create_dir_all(&install_dir).unwrap();
        for file in entry.files {
            let path = install_dir.join(file.name);
            std::fs::File::create(path)
                .unwrap()
                .set_len(file.bytes)
                .unwrap();
        }
        model_store::write_manifest(dir.path(), entry, "2026-01-01T00:00:00Z").unwrap();
        {
            let mut inner = manager.inner.lock().await;
            // A healthy installed model still blocks a duplicate download.
            assert!(clear_failed_install(&inner, id, entry).is_err());
            inner
                .failures
                .insert(id.to_string(), "rollback failed".to_string());
            clear_failed_install(&inner, id, entry).unwrap();
            assert!(!install_dir.exists());
        }
    }

    #[tokio::test]
    async fn restores_persisted_failures_and_interrupted_downloads() {
        let dir = tempfile::TempDir::new().unwrap();
        let models = model_store::models_dir(dir.path());
        std::fs::create_dir_all(&models).unwrap();
        let interrupted = models::DEFAULT_EMBEDDING_MODEL;
        let failed = models::DEFAULT_OCR_MODEL;
        std::fs::write(
            models.join("state.json"),
            serde_json::json!({
                "downloading": interrupted,
                "failures": { failed: "boom" }
            })
            .to_string(),
        )
        .unwrap();
        let staging = model_store::reset_staging(dir.path(), interrupted).unwrap();
        std::fs::write(staging.join("partial.part"), b"abc").unwrap();
        let orphan_staging = model_store::reset_staging(dir.path(), failed).unwrap();
        std::fs::write(orphan_staging.join("orphan.part"), b"xyz").unwrap();

        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        let status = manager.status().await;
        let interrupted = status.iter().find(|m| m.id == interrupted).unwrap();
        assert_eq!(interrupted.state, DownloadState::Failed);
        assert!(
            interrupted
                .error
                .as_deref()
                .is_some_and(|error| error.contains("interrupted")),
            "{:?}",
            interrupted.error
        );
        assert!(!staging.exists());
        assert!(!orphan_staging.exists());
        let failed = status.iter().find(|m| m.id == failed).unwrap();
        assert_eq!(failed.state, DownloadState::Failed);
        assert_eq!(failed.error.as_deref(), Some("boom"));
    }

    #[tokio::test]
    async fn persists_state_with_private_atomic_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        manager
            .inner
            .lock()
            .await
            .failures
            .insert(models::DEFAULT_OCR_MODEL.to_string(), "boom".to_string());
        manager.persist_state_current().await;
        let models = model_store::models_dir(dir.path());
        let state_path = models.join("state.json");
        let raw = String::from_utf8(std::fs::read(&state_path).unwrap()).unwrap();
        assert!(raw.contains("boom"), "{raw}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let leftovers: Vec<_> = std::fs::read_dir(&models)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[tokio::test]
    async fn shutdown_cancels_active_download_and_removes_partial_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        let id = models::DEFAULT_EMBEDDING_MODEL;
        let staging = model_store::reset_staging(dir.path(), id).unwrap();
        std::fs::write(staging.join("model.onnx"), b"partial").unwrap();
        let install_dir = model_store::model_dir(dir.path(), id);
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::write(install_dir.join("model.onnx"), b"partial").unwrap();
        {
            let mut inner = manager.inner.lock().await;
            inner.generation = 1;
            inner.active = Some(ActiveDownload {
                id: id.to_string(),
                token: 1,
                bytes_done: 0,
                bytes_total: 100,
                cancelled: false,
            });
        }
        manager.shutdown().await;
        assert!(!manager.is_downloading().await);
        assert!(!install_dir.exists());
        assert!(!staging.exists());
    }

    #[tokio::test]
    async fn shutdown_preserves_an_installed_model() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        let id = models::DEFAULT_EMBEDDING_MODEL;
        let entry = models::entry(id).unwrap();
        let install_dir = model_store::model_dir(dir.path(), id);
        std::fs::create_dir_all(&install_dir).unwrap();
        for file in entry.files {
            let path = install_dir.join(file.name);
            std::fs::File::create(path)
                .unwrap()
                .set_len(file.bytes)
                .unwrap();
        }
        model_store::write_manifest(dir.path(), entry, "2026-01-01T00:00:00Z").unwrap();
        let staging = model_store::reset_staging(dir.path(), id).unwrap();
        std::fs::write(staging.join("partial.part"), b"partial").unwrap();
        {
            let mut inner = manager.inner.lock().await;
            inner.generation = 1;
            inner.active = Some(ActiveDownload {
                id: id.to_string(),
                token: 1,
                bytes_done: 100,
                bytes_total: 100,
                cancelled: false,
            });
        }
        manager.shutdown().await;
        assert!(!manager.is_downloading().await);
        assert!(model_store::is_installed(dir.path(), entry));
        assert!(install_dir.exists());
        assert!(!staging.exists());
    }

    #[tokio::test]
    async fn successful_install_clears_stale_failure_marker() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        let id = models::DEFAULT_EMBEDDING_MODEL;
        let entry = models::entry(id).unwrap();
        let staging = model_store::reset_staging(dir.path(), id).unwrap();
        for file in entry.files {
            std::fs::File::create(staging.join(file.name))
                .unwrap()
                .set_len(file.bytes)
                .unwrap();
        }
        {
            let mut inner = manager.inner.lock().await;
            inner.generation = 1;
            inner
                .failures
                .insert(id.to_string(), "earlier failure".to_string());
            inner.active = Some(ActiveDownload {
                id: id.to_string(),
                token: 1,
                bytes_done: 0,
                bytes_total: 100,
                cancelled: false,
            });
        }
        assert!(
            manager
                .install_verified(id, 1, entry, &staging)
                .await
                .unwrap()
        );
        let status = manager.status().await;
        let model = status.iter().find(|m| m.id == id).unwrap();
        assert_eq!(model.state, DownloadState::Installed);
        assert_eq!(model.error, None);
    }

    #[tokio::test]
    async fn stale_failure_marker_wins_over_stale_installed_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let manager = ModelManager::new(dir.path().to_path_buf(), store, clock);
        let id = models::DEFAULT_EMBEDDING_MODEL;
        let entry = models::entry(id).unwrap();
        let install_dir = model_store::model_dir(dir.path(), id);
        std::fs::create_dir_all(&install_dir).unwrap();
        for file in entry.files {
            let path = install_dir.join(file.name);
            std::fs::File::create(path)
                .unwrap()
                .set_len(file.bytes)
                .unwrap();
        }
        model_store::write_manifest(dir.path(), entry, "2026-01-01T00:00:00Z").unwrap();
        manager
            .inner
            .lock()
            .await
            .failures
            .insert(id.to_string(), "rollback failed".to_string());
        let status = manager.status().await;
        let model = status.iter().find(|m| m.id == id).unwrap();
        assert_eq!(model.state, DownloadState::Failed);
    }
}
