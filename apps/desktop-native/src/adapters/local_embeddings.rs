//! Local embedding adapter: fastembed over ONNX models from the model store.
//!
//! The adapter never touches the network. `fastembed::TextEmbedding::
//! try_new_from_user_defined` loads the ONNX graph and tokenizer files that
//! the download manager already staged and hash-verified under
//! `models/<id>/`. Model load and inference run inside `spawn_blocking`, so
//! the async capture worker never blocks on ONNX.
//!
//! ONNX Runtime allows one environment per process. `ort_environment()` builds
//! it once from the installed dylib and every session (fastembed here, the
//! direct-ort OCR sessions in `local_ocr`) shares it.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use fastembed::{
    InitOptionsUserDefined, Pooling, QuantizationMode, TextEmbedding, UserDefinedEmbeddingModel,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, watch};

use crate::daemon::config::Config;
use crate::daemon::ports::{EmbeddingClient, EmbeddingResponse};
use crate::daemon::{models, models::ModelKind};

/// Which config section feeds one readiness check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSection {
    Ocr,
    Embeddings,
}

/// Build (once per process) the shared ONNX Runtime environment from the
/// installed dylib. `load-dynamic` means nothing ML ships in the binary. The
/// dylib arrives through the model download manager.
///
/// Only a successful build is cached. An early call can fail before the user
/// downloads the dylib, and that failure must stay retryable afterwards.
pub fn ort_environment(data_dir: &Path) -> Result<ort::environment::Environment> {
    static ENV: Mutex<Option<ort::environment::Environment>> = Mutex::new(None);
    let mut guard = ENV.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // ONNX Runtime permits one environment per process. Reuse it for every
    // data directory: the dylib is identical across directories and a second
    // environment cannot be created.
    if let Some(environment) = guard.as_ref() {
        return Ok(environment.clone());
    }
    let runtime = models::runtime_entry()
        .ok_or_else(|| anyhow::anyhow!("no ONNX Runtime entry for this platform"))?;
    let artifact = runtime
        .runtime_dylib
        .context("ONNX Runtime entry has no pinned dylib metadata")?;
    let dylib = crate::adapters::model_store::runtime_dylib_path(data_dir)
        .ok_or_else(|| anyhow::anyhow!("ONNX Runtime dylib is not installed yet"))?;
    // The dylib is native code loaded with dlopen, so re-verify the pinned
    // size and SHA-256 immediately before loading, not only at download time.
    crate::adapters::model_store::verify_file(&dylib, artifact.sha256, artifact.bytes)
        .map_err(|error| anyhow::anyhow!("refusing to load ONNX Runtime: {error}"))?;
    let environment = ort::init_from(&dylib)
        .map_err(|e| anyhow::anyhow!("loading ONNX Runtime from {}: {e}", dylib.display()))?
        .build()
        .map_err(|e| anyhow::anyhow!("initializing ONNX Runtime: {e}"))?;
    *guard = Some(environment.clone());
    Ok(environment)
}

/// Readiness check shared by the adapter and the IPC snapshot.
///
/// The configured model id and thread count are read from the live config
/// watch channel, so a config reload applies without a daemon restart.
#[derive(Clone)]
pub struct LocalModelReadiness {
    data_dir: PathBuf,
    section: ConfigSection,
    config_rx: watch::Receiver<Config>,
}

impl LocalModelReadiness {
    pub fn new(
        data_dir: PathBuf,
        section: ConfigSection,
        config_rx: watch::Receiver<Config>,
    ) -> Self {
        Self {
            data_dir,
            section,
            config_rx,
        }
    }

    /// Current config snapshot. A reload replaces it in place.
    fn cfg(&self) -> Config {
        self.config_rx.borrow().clone()
    }

    /// The configured model id for this section.
    pub fn model_id(&self) -> String {
        let cfg = self.cfg();
        match self.section {
            ConfigSection::Ocr => cfg.ocr.model_id,
            ConfigSection::Embeddings => cfg.embeddings.model_id,
        }
    }

    /// The configured intra-op thread count for the local sessions.
    pub fn threads(&self) -> usize {
        self.session_key().1
    }

    /// Model id and thread count from one config snapshot, so a reload cannot
    /// mix the two values for a single session load.
    pub fn session_key(&self) -> (String, usize) {
        let cfg = self.cfg();
        match self.section {
            ConfigSection::Ocr => (cfg.ocr.model_id, cfg.ocr.threads.max(1)),
            ConfigSection::Embeddings => (cfg.embeddings.model_id, cfg.embeddings.threads.max(1)),
        }
    }

    /// The configured catalog entry, when it exists and matches `kind`.
    pub fn entry(&self, kind: ModelKind) -> Option<&'static models::ModelEntry> {
        let id = self.model_id();
        models::entry(&id).filter(|entry| entry.kind == kind)
    }

    /// Whether the config section that owns this adapter is enabled.
    pub fn enabled(&self) -> bool {
        let cfg = self.cfg();
        match self.section {
            ConfigSection::Ocr => cfg.ocr.enabled,
            ConfigSection::Embeddings => cfg.embeddings.enabled,
        }
    }

    /// True when the configured model is installed and the runtime dylib is
    /// present.
    pub fn ready(&self, kind: ModelKind) -> bool {
        let Some(entry) = self.entry(kind) else {
            return false;
        };
        crate::adapters::model_store::is_installed(&self.data_dir, entry)
            && crate::adapters::model_store::runtime_dylib_path(&self.data_dir).is_some()
    }

    pub fn model_dir(&self) -> PathBuf {
        crate::adapters::model_store::model_dir(&self.data_dir, &self.model_id())
    }

    /// The resolved data directory (models live under `<data_dir>/models`).
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }
}

/// A loaded session plus the config key it was built for. A reload that
/// changes the model id or the thread count makes the next call rebuild.
struct LoadedEmbedding {
    key: (String, usize),
    session: Arc<TextEmbedding>,
}

/// Text embeddings from a local ONNX model. The fastembed session is built
/// lazily on first use and reused until the config key changes.
pub struct LocalEmbeddingClient {
    readiness: LocalModelReadiness,
    /// Taken out of the slot for each inference call so `embed(&mut self)`
    /// gets unique access; put back when the call finishes.
    session: AsyncMutex<Option<LoadedEmbedding>>,
}

impl LocalEmbeddingClient {
    pub fn new(readiness: LocalModelReadiness) -> Self {
        Self {
            readiness,
            session: AsyncMutex::new(None),
        }
    }

    /// The embedding dimension of the configured catalog model.
    pub fn dimensions(&self) -> usize {
        self.readiness
            .entry(ModelKind::Embeddings)
            .map(|entry| entry.dimensions)
            .unwrap_or(0)
    }

    /// The config key the current settings imply.
    fn session_key(&self) -> (String, usize) {
        self.readiness.session_key()
    }

    /// Build the session from installed files for the exact model key.
    /// Runs on a blocking thread.
    async fn load_session(&self, model_id: String, threads: usize) -> Result<Arc<TextEmbedding>> {
        let readiness = self.readiness.clone();
        tokio::task::spawn_blocking(move || build_session(&readiness, &model_id, threads))
            .await
            .context("embedding model load task panicked")?
    }
}

/// Build one fastembed session from files in the model directory. Pure file
/// reads plus ONNX session creation. No network access anywhere in this path.
fn build_session(
    readiness: &LocalModelReadiness,
    model_id: &str,
    threads: usize,
) -> Result<Arc<TextEmbedding>> {
    let Some(entry) =
        crate::daemon::models::entry(model_id).filter(|entry| entry.kind == ModelKind::Embeddings)
    else {
        bail!("configured embedding model '{model_id}' is not in the catalog");
    };
    let dir = crate::adapters::model_store::model_dir(readiness.data_dir(), model_id);
    let read = |name: &str| -> Result<Vec<u8>> {
        std::fs::read(dir.join(name))
            .with_context(|| format!("reading {name} from {}", dir.display()))
    };
    let tokenizer_files = fastembed::TokenizerFiles {
        tokenizer_file: read("tokenizer.json")?,
        config_file: read("config.json")?,
        special_tokens_map_file: read("special_tokens_map.json")?,
        tokenizer_config_file: read("tokenizer_config.json")?,
    };
    let user_model = UserDefinedEmbeddingModel::new(read("model.onnx")?, tokenizer_files)
        .with_pooling(pooling_for(entry.id))
        .with_quantization(quantization_for(entry.id));
    let environment = ort_environment(readiness.data_dir())?;
    let options = InitOptionsUserDefined::default()
        .with_environment(environment)
        .with_intra_threads(threads.max(1));
    let session = TextEmbedding::try_new_from_user_defined(user_model, options)
        .map_err(|e| anyhow::anyhow!("loading embedding model '{}': {e}", entry.id))?;
    Ok(Arc::new(session))
}

/// Pooling from the fastembed model table: BGE models use CLS pooling,
/// sentence-transformers MiniLM uses mean pooling.
fn pooling_for(model_id: &str) -> Pooling {
    match model_id {
        "bge-small-en-v1.5" | "bge-small-en-v1.5-q" => Pooling::Cls,
        _ => Pooling::Mean,
    }
}

/// Quantization mode from the fastembed model table. Only the pre-quantized
/// BGE graph is static; fp32 graphs use no quantization.
fn quantization_for(model_id: &str) -> QuantizationMode {
    match model_id {
        "bge-small-en-v1.5-q" => QuantizationMode::Static,
        _ => QuantizationMode::None,
    }
}

#[async_trait]
impl EmbeddingClient for LocalEmbeddingClient {
    fn embeddings_enabled(&self) -> bool {
        // Cheap per-call check (metadata reads only). The live config flag
        // gates the provider; a missing model reports disabled so the
        // pipeline treats the run as complete instead of failing every
        // capture with model errors.
        self.readiness.enabled() && self.readiness.ready(ModelKind::Embeddings)
    }

    fn model_id(&self) -> String {
        self.readiness.model_id()
    }

    async fn embed(&self, texts: &[String]) -> Result<EmbeddingResponse> {
        let key = self.session_key();
        if texts.is_empty() {
            return Ok(EmbeddingResponse {
                model_id: key.0,
                vectors: Vec::new(),
            });
        }
        if !self.readiness.ready(ModelKind::Embeddings) {
            bail!(
                "embedding model '{}' is not installed; download it in Settings → Local models",
                self.readiness.model_id()
            );
        }
        // Hold the session lock through load and inference so a concurrent
        // call waits for the one session instead of loading a duplicate copy
        // of the model.
        let mut slot = self.session.lock().await;
        if slot
            .as_ref()
            .map(|loaded| loaded.key != key)
            .unwrap_or(true)
        {
            let session = self.load_session(key.0.clone(), key.1).await?;
            *slot = Some(LoadedEmbedding {
                key: key.clone(),
                session,
            });
        }
        let LoadedEmbedding {
            key: loaded_key,
            session,
        } = slot
            .take()
            .context("embedding session missing after load")?;
        let model_id = loaded_key.0.clone();
        let restore_key = loaded_key.clone();
        let owned = texts.to_vec();
        let joined = tokio::task::spawn_blocking(move || match Arc::try_unwrap(session) {
            Ok(mut session) => {
                let result = session
                    .embed(owned, None)
                    .map_err(|e| anyhow::anyhow!("embedding inference failed: {e}"));
                (
                    result,
                    LoadedEmbedding {
                        key: loaded_key,
                        session: Arc::new(session),
                    },
                )
            }
            Err(shared) => (
                Err(anyhow::anyhow!("embedding session is already in use")),
                LoadedEmbedding {
                    key: loaded_key,
                    session: shared,
                },
            ),
        })
        .await;
        let (result, loaded) = match joined {
            Ok(pair) => pair,
            Err(error) => {
                // Rebuild the session for the key that was taken so a
                // panicked task cannot leave the slot permanently empty.
                let session = self
                    .load_session(restore_key.0.clone(), restore_key.1)
                    .await?;
                *slot = Some(LoadedEmbedding {
                    key: restore_key,
                    session,
                });
                return Err(error).context("embedding task panicked");
            }
        };
        // Put the session back for the next call. Inference errors restore
        // the session before the error is returned.
        *slot = Some(loaded);
        drop(slot);
        Ok(EmbeddingResponse {
            model_id,
            vectors: result?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_reads_the_owning_config_section() {
        let (tx, rx) = watch::channel(Config::default());
        let ocr = LocalModelReadiness::new(PathBuf::new(), ConfigSection::Ocr, rx.clone());
        let embeddings = LocalModelReadiness::new(PathBuf::new(), ConfigSection::Embeddings, rx);
        assert!(!ocr.enabled());
        assert!(!embeddings.enabled());
        let mut cfg = Config::default();
        cfg.ocr.enabled = true;
        tx.send(cfg).unwrap();
        assert!(ocr.enabled());
        assert!(!embeddings.enabled());
        let mut cfg = Config::default();
        cfg.embeddings.enabled = true;
        tx.send(cfg).unwrap();
        assert!(!ocr.enabled());
        assert!(embeddings.enabled());
    }

    #[test]
    fn ort_environment_reports_missing_dylib() {
        let dir = tempfile::TempDir::new().unwrap();
        let err = ort_environment(dir.path()).unwrap_err().to_string();
        assert!(err.contains("not installed"), "{err}");
    }

    #[test]
    fn ort_environment_rejects_a_tampered_dylib() {
        let dir = tempfile::TempDir::new().unwrap();
        let entry = models::runtime_entry().unwrap();
        let artifact = entry.runtime_dylib.unwrap();
        let install = crate::adapters::model_store::model_dir(dir.path(), entry.id);
        std::fs::create_dir_all(&install).unwrap();
        std::fs::File::create(install.join(models::RUNTIME_FILE))
            .unwrap()
            .set_len(artifact.bytes)
            .unwrap();
        let err = ort_environment(dir.path()).unwrap_err().to_string();
        assert!(err.contains("refusing to load"), "{err}");
    }
}
