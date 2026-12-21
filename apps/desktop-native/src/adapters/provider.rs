//! Provider routing for OCR and embeddings.
//!
//! Each routing client owns both paths — the local ONNX adapter and the HTTP
//! adapter — and reads `provider` from the live config watch channel on every
//! call. A config reload that flips `local`/`http`, changes `model_id`, or
//! changes `threads` therefore applies without a daemon restart.

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use tokio::sync::watch;

use crate::daemon::config::Config;
use crate::daemon::ports::{EmbeddingClient, EmbeddingResponse, OcrClient, OcrResponse};

use super::api::ApiAdapters;
use super::local_embeddings::LocalEmbeddingClient;
use super::local_ocr::LocalOcrClient;

/// Routes each OCR call to the local or HTTP adapter, following reloads.
pub struct RoutingOcrClient {
    local: Arc<LocalOcrClient>,
    http: Arc<ApiAdapters>,
    config_rx: watch::Receiver<Config>,
}

impl RoutingOcrClient {
    pub fn new(
        local: Arc<LocalOcrClient>,
        http: Arc<ApiAdapters>,
        config_rx: watch::Receiver<Config>,
    ) -> Self {
        Self {
            local,
            http,
            config_rx,
        }
    }

    /// The provider from the current config. The watch guard never crosses
    /// an await point.
    fn use_local(&self) -> bool {
        self.config_rx.borrow().ocr.provider == "local"
    }
}

#[async_trait]
impl OcrClient for RoutingOcrClient {
    fn ocr_enabled(&self) -> bool {
        if self.use_local() {
            self.local.ocr_enabled()
        } else {
            self.http.ocr_enabled()
        }
    }

    fn model_id(&self) -> String {
        if self.use_local() {
            self.local.model_id()
        } else {
            <ApiAdapters as OcrClient>::model_id(&self.http)
        }
    }

    async fn ocr(&self, png_crop: &[u8], language: &str) -> Result<OcrResponse> {
        if self.use_local() {
            self.local.ocr(png_crop, language).await
        } else {
            self.http.ocr(png_crop, language).await
        }
    }
}

/// Routes each embedding call to the local or HTTP adapter, following reloads.
pub struct RoutingEmbeddingClient {
    local: Arc<LocalEmbeddingClient>,
    http: Arc<ApiAdapters>,
    config_rx: watch::Receiver<Config>,
}

impl RoutingEmbeddingClient {
    pub fn new(
        local: Arc<LocalEmbeddingClient>,
        http: Arc<ApiAdapters>,
        config_rx: watch::Receiver<Config>,
    ) -> Self {
        Self {
            local,
            http,
            config_rx,
        }
    }

    fn use_local(&self) -> bool {
        self.config_rx.borrow().embeddings.provider == "local"
    }
}

#[async_trait]
impl EmbeddingClient for RoutingEmbeddingClient {
    fn embeddings_enabled(&self) -> bool {
        if self.use_local() {
            self.local.embeddings_enabled()
        } else {
            self.http.embeddings_enabled()
        }
    }

    fn model_id(&self) -> String {
        if self.use_local() {
            self.local.model_id()
        } else {
            <ApiAdapters as EmbeddingClient>::model_id(&self.http)
        }
    }

    async fn embed(&self, texts: &[String]) -> Result<EmbeddingResponse> {
        if self.use_local() {
            self.local.embed(texts).await
        } else {
            self.http.embed(texts).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::local_embeddings::{ConfigSection, LocalModelReadiness};
    use crate::adapters::runtime::EnvSecrets;
    use crate::adapters::store::Store;
    use crate::daemon::ports::SharedStore;
    use std::sync::Arc;

    /// A reload that flips `embeddings.provider` must change which adapter
    /// answers, without reconstructing the routing client.
    #[tokio::test]
    async fn routing_follows_provider_reloads() {
        let dir = tempfile::TempDir::new().unwrap();
        let store: SharedStore = Arc::new(Store::open(&dir.path().join("ldb")).unwrap());
        let mut cfg = Config::default();
        cfg.embeddings.enabled = true;
        cfg.embeddings.provider = "http".to_string();
        let (tx, rx) = tokio::sync::watch::channel(cfg.clone());
        let http = Arc::new(
            ApiAdapters::new(
                cfg,
                store,
                Arc::new(EnvSecrets),
                dir.path().to_path_buf(),
                Arc::new(crate::adapters::metadata::FileModelMetadata::new(
                    dir.path().to_path_buf(),
                )),
            )
            .expect("http adapters")
            .with_config(rx.clone()),
        );
        let readiness = LocalModelReadiness::new(
            dir.path().to_path_buf(),
            ConfigSection::Embeddings,
            rx.clone(),
        );
        let routing =
            RoutingEmbeddingClient::new(Arc::new(LocalEmbeddingClient::new(readiness)), http, rx);

        // http path: the config says embeddings are enabled.
        assert!(routing.embeddings_enabled());
        let baseline = routing.model_id();

        // Reload to local: the local path answers next. The model is not
        // installed in this temp dir, so the local adapter reports disabled
        // even though the HTTP config still says enabled.
        let mut next = tx.borrow().clone();
        next.embeddings.provider = "local".to_string();
        tx.send(next).expect("watch receiver alive");
        assert!(!routing.embeddings_enabled());
        assert_ne!(
            routing.model_id(),
            baseline,
            "the local path must answer with the local model id"
        );
    }
}
