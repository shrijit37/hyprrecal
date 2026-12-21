//! Filesystem and HTTP adapter for the local-model repository port.
//!
//! The manager owns download slots and milestone events. This adapter owns
//! the `models/` layout, the `state.json` side file, bounded HTTPS downloads
//! with allowlisted redirects, streaming SHA-256 verification, atomic commit,
//! and staging cleanup.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use sha2::Digest;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::io::AsyncWriteExt;
use tracing::warn;

use crate::adapters::model_store;
use crate::daemon::models::{self, ModelEntry, ModelKind};
use crate::daemon::ports::{InstallOutcome, ModelRepository, ModelState};

/// Per-file hard cap (largest catalog file is ~470 MB).
const MAX_FILE_BYTES: u64 = 600 * 1024 * 1024;
const STATE_FILE: &str = "state.json";

/// Filesystem-backed model repository rooted at the data directory.
pub struct FsModelRepository {
    data_dir: PathBuf,
}

impl FsModelRepository {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    fn state_path(&self) -> PathBuf {
        model_store::models_dir(&self.data_dir).join(STATE_FILE)
    }

    /// Stream one file to `dest` and verify its exact size and SHA-256.
    async fn fetch_verified(
        http: &reqwest::Client,
        file: &models::ModelFile,
        dest: &Path,
        model_id: &str,
        cancelled: &AtomicBool,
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
        let result =
            stream_verified_body(response, dest, model_id, cancelled, sha256, expected_bytes).await;
        if result.is_err() {
            // Never leave a partial or mismatched file behind in staging.
            let _ = tokio::fs::remove_file(dest).await;
        }
        result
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

/// Stream the response body to `dest` while hashing and enforcing the hard
/// cap and cancellation between chunks.
async fn stream_verified_body(
    mut response: reqwest::Response,
    dest: &Path,
    model_id: &str,
    cancelled: &AtomicBool,
    expected_sha256: &str,
    expected_bytes: u64,
) -> Result<()> {
    let mut file = tokio::fs::File::create(dest)
        .await
        .with_context(|| format!("creating {}", dest.display()))?;
    let mut hasher = sha2::Sha256::new();
    let mut total: u64 = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("reading body of {model_id}"))?
    {
        if cancelled.load(Ordering::Relaxed) {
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

#[async_trait]
impl ModelRepository for FsModelRepository {
    fn load_state(&self) -> ModelState {
        std::fs::read(self.state_path())
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    async fn save_state(&self, state: &ModelState) -> Result<()> {
        let path = self.state_path();
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let json = serde_json::to_vec(state)?;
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
        if let Err(error) = result {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(error).with_context(|| format!("writing {}", path.display()));
        }
        Ok(())
    }

    fn is_installed(&self, entry: &ModelEntry) -> bool {
        model_store::is_installed(&self.data_dir, entry)
    }

    fn disk_usage(&self, id: &str) -> u64 {
        model_store::disk_usage(&self.data_dir, id)
    }

    fn runtime_available(&self) -> bool {
        model_store::runtime_dylib_path(&self.data_dir).is_some()
    }

    fn remove_model(&self, id: &str) -> Result<bool> {
        model_store::remove_model(&self.data_dir, id)
    }

    fn remove_staging(&self, id: &str) -> Result<()> {
        model_store::remove_staging(&self.data_dir, id)
    }

    fn prune_staging(&self, keep: Option<&str>) -> Result<()> {
        model_store::prune_staging(&self.data_dir, keep)
    }

    async fn install(
        &self,
        entry: &ModelEntry,
        installed_at: &str,
        progress: Arc<AtomicU64>,
        cancelled: Arc<AtomicBool>,
    ) -> Result<InstallOutcome> {
        let id = entry.id;
        let staging = model_store::reset_staging(&self.data_dir, id)?;
        let http = download_client()?;
        for file in entry.files {
            if cancelled.load(Ordering::Relaxed) {
                let _ = self.remove_staging(id);
                return Ok(InstallOutcome::Cancelled);
            }
            let dest = staging.join(file.name);
            if let Err(error) = Self::fetch_verified(&http, file, &dest, id, &cancelled).await {
                let _ = tokio::fs::remove_file(&dest).await;
                let _ = self.remove_staging(id);
                if cancelled.load(Ordering::Relaxed) {
                    return Ok(InstallOutcome::Cancelled);
                }
                return Err(error).with_context(|| format!("downloading {}", file.name));
            }
            if cancelled.load(Ordering::Relaxed) {
                let _ = self.remove_staging(id);
                return Ok(InstallOutcome::Cancelled);
            }
            progress.fetch_add(file.bytes, Ordering::Relaxed);
        }

        if cancelled.load(Ordering::Relaxed) {
            let _ = self.remove_staging(id);
            return Ok(InstallOutcome::Cancelled);
        }

        // Every file is verified in staging. Commit files and manifest, then
        // check cancellation again; a cancel that arrives during commit rolls
        // the installed files back.
        let install_dir = model_store::model_dir(&self.data_dir, id);
        let result = (|| -> Result<()> {
            std::fs::create_dir_all(&install_dir)
                .with_context(|| format!("creating {}", install_dir.display()))?;
            if entry.kind == ModelKind::Runtime {
                model_store::install_runtime_from_tarball(&self.data_dir, entry, &staging)?;
            } else {
                for file in entry.files {
                    let from = staging.join(file.name);
                    let to = install_dir.join(file.name);
                    std::fs::rename(&from, &to)
                        .with_context(|| format!("installing {}", file.name))?;
                }
            }
            model_store::write_manifest(&self.data_dir, entry, installed_at)?;
            Ok(())
        })();
        result?;
        if cancelled.load(Ordering::Relaxed) {
            if let Err(error) = self.remove_model(id) {
                warn!(model = %id, error = %error, "rolling back cancelled install failed");
            }
            return Ok(InstallOutcome::Cancelled);
        }
        if let Err(error) = std::fs::remove_dir_all(&staging) {
            warn!(model = %id, error = %error, "removing staging after install failed");
        }
        Ok(InstallOutcome::Installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    async fn saves_state_with_private_atomic_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = FsModelRepository::new(dir.path().to_path_buf());
        let mut state = ModelState::default();
        state
            .failures
            .insert(models::DEFAULT_OCR_MODEL.to_string(), "boom".to_string());
        repo.save_state(&state).await.unwrap();
        let models_dir = model_store::models_dir(dir.path());
        let state_path = models_dir.join(STATE_FILE);
        let raw = std::fs::read_to_string(&state_path).unwrap();
        assert!(raw.contains("boom"), "{raw}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let leftovers: Vec<_> = std::fs::read_dir(&models_dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        assert_eq!(
            repo.load_state().failures.get(models::DEFAULT_OCR_MODEL),
            Some(&"boom".to_string())
        );
    }
}
