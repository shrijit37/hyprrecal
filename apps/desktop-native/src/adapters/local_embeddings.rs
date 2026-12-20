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
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;

use crate::daemon::ports::EmbeddingClient;
use crate::daemon::{models, models::ModelKind};

/// Build (once per process) the shared ONNX Runtime environment from the
/// installed dylib. `load-dynamic` means nothing ML ships in the binary; the
/// dylib arrives through the model download manager.
pub fn ort_environment(data_dir: &Path) -> Result<ort::environment::Environment> {
    static ENV: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();
    let resolved = ENV.get_or_init(|| {
        let dylib = crate::adapters::model_store::runtime_dylib_path(data_dir)
            .ok_or_else(|| "ONNX Runtime dylib is not installed yet".to_string())?;
        let builder = ort::init_from(&dylib)
            .map_err(|e| format!("loading ONNX Runtime from {}: {e}", dylib.display()))?;
        builder
            .build()
            .map_err(|e| format!("initializing ONNX Runtime: {e}"))
    });
    match resolved {
        Ok(env) => Ok(env.clone()),
        Err(message) => bail!("{message}"),
    }
}

/// Readiness check shared by the adapter and the IPC snapshot.
#[derive(Clone)]
pub struct LocalModelReadiness {
    data_dir: PathBuf,
    model_id: String,
}

impl LocalModelReadiness {
    pub fn new(data_dir: PathBuf, model_id: String) -> Self {
        Self { data_dir, model_id }
    }

    /// The configured catalog entry, when it exists and matches `kind`.
    pub fn entry(&self, kind: ModelKind) -> Option<&'static models::ModelEntry> {
        models::entry(&self.model_id).filter(|entry| entry.kind == kind)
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
        crate::adapters::model_store::model_dir(&self.data_dir, &self.model_id)
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    /// The resolved data directory (models live under `<data_dir>/models`).
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }
}

/// Text embeddings from a local ONNX model. The fastembed session is built
/// lazily on first use and reused for the life of the client; config reloads
/// swap the whole client (the composition root owns that).
pub struct LocalEmbeddingClient {
    readiness: LocalModelReadiness,
    /// Taken out of the slot for each inference call so `embed(&mut self)`
    /// gets unique access; put back when the call finishes.
    session: Arc<Mutex<Option<Arc<TextEmbedding>>>>,
}

impl LocalEmbeddingClient {
    pub fn new(readiness: LocalModelReadiness) -> Self {
        Self {
            readiness,
            session: Arc::new(Mutex::new(None)),
        }
    }

    /// The embedding dimension of the configured catalog model.
    pub fn dimensions(&self) -> usize {
        self.readiness
            .entry(ModelKind::Embeddings)
            .map(|entry| entry.dimensions)
            .unwrap_or(0)
    }

    /// Build the session from installed files. Runs on a blocking thread.
    async fn load_session(&self) -> Result<Arc<TextEmbedding>> {
        let readiness = self.readiness.clone();
        tokio::task::spawn_blocking(move || build_session(&readiness))
            .await
            .context("embedding model load task panicked")?
    }
}

/// Build one fastembed session from files in the model directory. Pure file
/// reads plus ONNX session creation; no network access anywhere in this path.
fn build_session(readiness: &LocalModelReadiness) -> Result<Arc<TextEmbedding>> {
    let Some(entry) = readiness.entry(ModelKind::Embeddings) else {
        bail!(
            "configured embedding model '{}' is not in the catalog",
            readiness.model_id()
        );
    };
    let dir = readiness.model_dir();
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
    let environment = ort_environment(&readiness.data_dir)?;
    let options = InitOptionsUserDefined::default().with_environment(environment);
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
        // Cheap per-call check (metadata reads only). A missing model reports
        // disabled so the pipeline treats the run as complete instead of
        // failing every capture with model errors.
        self.readiness.ready(ModelKind::Embeddings)
    }

    fn model_id(&self) -> String {
        self.readiness.model_id().to_string()
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        if !self.readiness.ready(ModelKind::Embeddings) {
            bail!(
                "embedding model '{}' is not installed; download it in Settings → Local models",
                self.readiness.model_id()
            );
        }
        // Load on first use, then take the session out for exclusive access.
        let taken = {
            let mut guard = self.session.lock().await;
            if guard.is_none() {
                *guard = Some(self.load_session().await?);
            }
            guard
                .take()
                .context("embedding session missing after load")?
        };
        let owned = texts.to_vec();
        let (result, session) = tokio::task::spawn_blocking(move || match Arc::try_unwrap(taken) {
            Ok(mut session) => {
                let result = session
                    .embed(owned, None)
                    .map_err(|e| anyhow::anyhow!("embedding inference failed: {e}"));
                (result, Arc::new(session))
            }
            Err(shared) => (
                Err(anyhow::anyhow!("embedding session is already in use")),
                shared,
            ),
        })
        .await
        .context("embedding task panicked")?;
        // Put the session back for the next call.
        *self.session.lock().await = Some(session);
        result
    }
}
