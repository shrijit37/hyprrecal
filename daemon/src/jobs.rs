//! Scheduled LLM jobs: project inference, hourly and daily summaries.
//!
//! Jobs run on separate timers and are no-ops until their endpoints are
//! configured. Every run is logged to LevelDB with timings and status.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Mutex, task::JoinHandle};
use tracing::{info, warn};

use crate::{api::ApiAdapters, config::Config, store::SharedStore};

pub struct JobScheduler {
    cfg: Arc<Mutex<Config>>,
    store: SharedStore,
    handles: Vec<JoinHandle<()>>,
    cancel: Arc<tokio::sync::Notify>,
}

impl JobScheduler {
    pub fn new(cfg: Config, store: SharedStore) -> Result<Self> {
        Ok(Self {
            cfg: Arc::new(Mutex::new(cfg)),
            store,
            handles: Vec::new(),
            cancel: Arc::new(tokio::sync::Notify::new()),
        })
    }

    pub fn update_config(&mut self, cfg: Config) -> Result<()> {
        let mut guard = self.cfg.try_lock().context("config lock busy")?;
        *guard = cfg;
        Ok(())
    }

    pub async fn start(&mut self) {
        let cancel = self.cancel.clone();
        let cfg = self.cfg.clone();
        let store = self.store.clone();
        let summaries = {
            let guard = self.cfg.lock().await;
            (
                guard.summaries.hourly_enabled,
                guard.summaries.daily_enabled,
            )
        };
        self.handles.push(tokio::spawn(async move {
            loop {
                let interval = {
                    let c = cfg.lock().await;
                    if c.project_tracking.enabled && !c.llm.endpoint.is_empty() {
                        Duration::from_secs(c.project_tracking.inference_interval_secs.max(60))
                    } else {
                        Duration::from_secs(3600)
                    }
                };
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {
                        let c = cfg.lock().await.clone();
                        if c.project_tracking.enabled && !c.llm.endpoint.is_empty()
                            && let Err(e) = run_project_inference(&c, &store).await {
                                warn!(error = %e, "project inference failed");
                            }
                    }
                    _ = cancel.notified() => break,
                }
            }
        }));

        for (kind, enabled) in [("hourly", summaries.0), ("daily", summaries.1)] {
            if !enabled {
                continue;
            }
            let cancel = self.cancel.clone();
            let cfg = self.cfg.clone();
            let store = self.store.clone();
            self.handles.push(tokio::spawn(async move {
                let period = if kind == "hourly" {
                    Duration::from_secs(3600)
                } else {
                    Duration::from_secs(86_400)
                };
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(period) => {
                            let c = cfg.lock().await.clone();
                            if c.llm.endpoint.is_empty() { continue; }
                            if let Err(e) = run_summary(&c, &store, kind).await {
                                warn!(error = %e, kind, "summary job failed");
                            }
                        }
                        _ = cancel.notified() => break,
                    }
                }
            }));
        }
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.cancel.notify_waiters();
        for handle in self.handles.drain(..) {
            handle.abort();
        }
        Ok(())
    }
}

async fn run_project_inference(cfg: &Config, store: &SharedStore) -> Result<()> {
    let adapters = ApiAdapters::new(cfg.clone(), store.clone())?;
    let prompt = json!([{
        "role": "system",
        "content": "Infer the current project from recent screen context. Return JSON with name, confidence, reason."
    }]);
    let response = adapters
        .llm(prompt.as_array().unwrap().clone(), Vec::new())
        .await?;
    let confidence = response
        .pointer("/confidence")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let accepted = confidence >= cfg.project_tracking.threshold;
    store
        .append_now(
            "project_inference",
            &json!({
                "timestamp": crate::config::now_iso(),
                "response": response,
                "confidence": confidence,
                "threshold": cfg.project_tracking.threshold,
                "accepted": accepted,
            }),
        )
        .await?;
    info!(confidence, accepted, "project inference complete");
    Ok(())
}

async fn run_summary(cfg: &Config, store: &SharedStore, kind: &str) -> Result<()> {
    let adapters = ApiAdapters::new(cfg.clone(), store.clone())?;
    let messages = json!([{
        "role": "system",
        "content": format!("Produce a {kind} work summary from the provided context with timestamps.")
    }]);
    let response = adapters
        .llm(messages.as_array().unwrap().clone(), Vec::new())
        .await?;
    store
        .append_now(
            "summary",
            &json!({
                "period": kind,
                "generated_at": crate::config::now_iso(),
                "content": response,
            }),
        )
        .await?;
    Ok(())
}
