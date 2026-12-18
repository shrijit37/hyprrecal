//! Capture pipeline: focus -> skip -> screenshot -> diff -> OCR -> embedding.
//!
//! One tick runs at most one capture. Network work is queued so the periodic
//! timer never waits on an API. Every stage emits time-backed LevelDB records.

use anyhow::{Context, Result};
use serde_json::json;
use std::{path::PathBuf, time::Duration};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::{
    api::{ApiAdapters, PostgresSink},
    artifacts,
    capture::Screenshotter,
    config::Config,
    diff::{self, DiffStats, GrayImage, Rect},
    focus::{FocusInference, FocusInfo, SkipDecision, SkipPhase, process_name},
    jobs::JobScheduler,
    store::SharedStore,
};

#[derive(Debug, Clone)]
pub struct WorkItem {
    pub run_id: String,
    pub focus: FocusInfo,
    pub skips: Vec<SkipDecision>,
    pub crops: Vec<CropRecord>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CropRecord {
    pub region: Rect,
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: usize,
}

pub struct Pipeline {
    cfg: Config,
    store: SharedStore,
    focus: FocusInference,
    screenshot: Screenshotter,
    previous: Option<GrayImage>,
    work_tx: mpsc::Sender<WorkItem>,
    config_tx: watch::Sender<Config>,
    worker: Option<tokio::task::JoinHandle<()>>,
    jobs: JobScheduler,
    next_tick: tokio::time::Instant,
    last_idle: bool,
}

impl Pipeline {
    pub async fn new(cfg: Config, store: SharedStore) -> Result<Self> {
        let focus = FocusInference::new(&cfg)?;
        let screenshot = Screenshotter::new(&cfg);
        let mut jobs = JobScheduler::new(cfg.clone(), store.clone())?;
        jobs.start().await;
        let (work_tx, work_rx) = mpsc::channel(8);
        let (config_tx, config_rx) = watch::channel(cfg.clone());
        let worker = tokio::spawn(Self::worker_loop(
            cfg.clone(),
            store.clone(),
            work_rx,
            config_rx,
        ));
        Ok(Self {
            cfg,
            store,
            focus,
            screenshot,
            previous: None,
            work_tx,
            config_tx,
            worker: Some(worker),
            jobs,
            next_tick: tokio::time::Instant::now(),
            last_idle: false,
        })
    }

    pub async fn update_config(&mut self, cfg: Config) -> Result<()> {
        self.focus.from_config_mut(&cfg)?;
        self.screenshot = Screenshotter::new(&cfg);
        self.jobs.update_config(cfg.clone())?;
        self.cfg = cfg;
        let _ = self.config_tx.send(self.cfg.clone());
        Ok(())
    }

    /// Wait until the next scheduled capture, then run one capture. After an
    /// idle frame the next capture is delayed by at least `idle_debounce_secs`.
    pub async fn tick(&mut self) -> Result<()> {
        tokio::time::sleep_until(self.next_tick).await;
        let result = self.capture_once().await;
        let delay = next_capture_delay(
            self.cfg.capture.interval(),
            self.cfg.capture.idle_debounce_secs,
            self.last_idle,
        )
        .min(Duration::from_secs(86_400));
        self.next_tick = tokio::time::Instant::now() + delay;
        result
    }

    pub async fn capture_once(&mut self) -> Result<()> {
        let run_id = Uuid::new_v4().to_string();
        let started = chrono::Utc::now();
        self.last_idle = false;
        let (focus, focus_unavailable) = focus_state(self.focus.current());
        // Without a focus signal, class/title/workspace skip rules cannot be
        // evaluated. Fail closed before evaluating any rule or recording a
        // decision against empty window data, unless the user opted out.
        if let Some(reason) = focus_unavailable.as_deref()
            && self.cfg.privacy.require_focus
        {
            self.store
                .append_now(
                    "focus_unavailable",
                    &json!({"run_id": run_id, "reason": reason}),
                )
                .await?;
            self.store
                .append_now(
                    "focus_observation",
                    &json!({
                        "run_id": run_id,
                        "focus": focus,
                        "skips": [],
                        "focus_unavailable": reason,
                    }),
                )
                .await?;
            self.store
                .append_now(
                    "capture_skipped",
                    &json!({"run_id": run_id, "reason": reason}),
                )
                .await?;
            self.record_run(&run_id, started.to_rfc3339(), "skipped", None)
                .await?;
            warn!(reason, "focus unavailable; skipping capture (fail closed)");
            return Ok(());
        }

        // Always evaluate every phase. `enforce_skip_list` only gates whether a
        // Capture-phase skip blocks the screenshot: disabling it must not drop
        // OCR/embedding/LLM skip decisions, or a private window could be
        // inferred/uploaded without consent.
        let skips = self.focus.evaluate(&focus, &self.cfg);
        let capture_skipped = self.cfg.capture.enforce_skip_list
            && skips
                .iter()
                .any(|s| s.phase == SkipPhase::Capture && s.skipped);

        self.store
            .append_now(
                "focus_observation",
                &json!({
                    "run_id": run_id,
                    "focus": focus,
                    "skips": skips,
                    "focus_unavailable": focus_unavailable,
                    "process_name": process_name(focus.pid),
                }),
            )
            .await?;

        if capture_skipped {
            info!(reason = ?skips.iter().find(|s| s.skipped).map(|s| &s.reason), "window skipped");
            self.store
                .append_now(
                    "capture_skipped",
                    &json!({"run_id": run_id, "skips": skips}),
                )
                .await?;
            self.record_run(&run_id, started.to_rfc3339(), "skipped", None)
                .await?;
            return Ok(());
        }

        let region = if self.cfg.capture.capture_focused_window {
            match focus.capture_region() {
                Some(region) => Some(region),
                None => {
                    let reason = "focused-window geometry unavailable";
                    self.store
                        .append_now(
                            "capture_skipped",
                            &json!({"run_id": run_id, "reason": reason}),
                        )
                        .await?;
                    self.record_run(&run_id, started.to_rfc3339(), "skipped", None)
                        .await?;
                    warn!(reason, "capture skipped (fail closed)");
                    return Ok(());
                }
            }
        } else {
            None
        };
        let capture = self
            .screenshot
            .capture(region)
            .await
            .with_context(|| "taking screenshot")?;
        let stored_frame = if self.cfg.privacy.retention_mode == "full_frame" {
            match self
                .save_full_frame(&run_id, &capture.png_bytes, started.timestamp_millis())
                .await
            {
                Ok(path) => Some(path),
                Err(e) => {
                    warn!(error = %e, "could not store full frame");
                    None
                }
            }
        } else {
            None
        };
        self.store
            .append_now(
                "frame",
                &json!({
                    "run_id": run_id,
                    "timestamp": capture.timestamp,
                    "width": capture.width,
                    "height": capture.height,
                    "sha256": capture.sha256,
                    "backend": capture.backend,
                    "stored_frame": stored_frame,
                }),
            )
            .await?;

        let gray = diff::rgba_to_gray(&capture.rgba)?;
        let current = GrayImage::new(capture.width, capture.height, gray)?;
        let (stats, crops) = match &self.previous {
            Some(prev) => {
                let stats = diff::compute(
                    prev,
                    &current,
                    &self.cfg.diff,
                    self.cfg.privacy.max_cropped_regions,
                )?;
                let crops = self
                    .save_crops(
                        &run_id,
                        &capture.rgba,
                        capture.width,
                        capture.height,
                        &stats.regions,
                        started.timestamp_millis(),
                    )
                    .await?;
                (stats, crops)
            }
            None => {
                let mut stats = diff::compute(
                    &current,
                    &current,
                    &self.cfg.diff,
                    self.cfg.privacy.max_cropped_regions,
                )?;
                stats.is_idle = false; // first frame establishes baseline
                (stats, Vec::new())
            }
        };
        self.previous = Some(current);

        self.store
            .append_now(
                "diff_result",
                &json!({"run_id": run_id, "stats": stats, "crops": crops}),
            )
            .await?;

        if stats.is_idle {
            self.store
                .append_now(
                    "idle",
                    &json!({
                        "run_id": run_id,
                        "since": self.previous.as_ref().map(|_| crate::config::now_iso()),
                        "changed_pixels": stats.changed_pixels,
                        "changed_ratio": stats.changed_ratio,
                        "threshold": self.cfg.diff.idle_changed_ratio,
                    }),
                )
                .await?;
            info!(run_id = %run_id, "idle: no meaningful diff");
            self.last_idle = true;
        } else {
            let work = WorkItem {
                run_id: run_id.clone(),
                focus,
                skips: skips.clone(),
                crops: crops.clone(),
            };
            match self.work_tx.try_send(work) {
                Ok(()) => debug!(run_id = %run_id, "queued OCR/embedding work"),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    warn!("work queue full; dropping downstream inference for this frame");
                    self.store
                        .append_now(
                            "work_dropped",
                            &json!({"run_id": run_id, "reason": "queue_full"}),
                        )
                        .await?;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    warn!("work queue closed");
                }
            }
        }

        self.record_run(
            &run_id,
            started.to_rfc3339(),
            if stats.is_idle { "idle" } else { "changed" },
            Some(&stats),
        )
        .await?;
        Ok(())
    }

    async fn save_crops(
        &self,
        run_id: &str,
        rgba: &[u8],
        width: u32,
        height: u32,
        regions: &[Rect],
        captured_at_ms: i64,
    ) -> Result<Vec<CropRecord>> {
        use sha2::{Digest, Sha256};
        if matches!(
            self.cfg.privacy.retention_mode.as_str(),
            "off" | "hash_only"
        ) {
            return Ok(Vec::new());
        }
        let dir = Config::data_dir().join("crops").join(run_id);
        tokio::fs::create_dir_all(&dir).await?;
        artifacts::write_timestamp(&artifacts::crop_timestamp_path(&dir), captured_at_ms).await?;
        let mut out = Vec::with_capacity(regions.len());
        for (i, region) in regions.iter().enumerate() {
            let raw = diff::crop_rgba(rgba, width, height, region)?;
            if raw.len() > self.cfg.privacy.max_cropped_bytes {
                warn!("crop exceeds byte cap; skipping");
                continue;
            }
            let png = encode_png(&raw, region.width, region.height)?;
            let mut hasher = Sha256::new();
            hasher.update(&png);
            let sha = hex(&hasher.finalize());
            let path = dir.join(format!("{i:03}.png"));
            tokio::fs::write(&path, &png).await?;
            out.push(CropRecord {
                region: region.clone(),
                path,
                sha256: sha,
                bytes: png.len(),
            });
        }
        Ok(out)
    }

    /// Persist the full screenshot only when the user explicitly selects
    /// `retention_mode = full_frame`. Returns the stored path string.
    async fn save_full_frame(
        &self,
        run_id: &str,
        png: &[u8],
        captured_at_ms: i64,
    ) -> Result<String> {
        use sha2::{Digest, Sha256};
        if png.len() > self.cfg.privacy.max_cropped_bytes {
            anyhow::bail!("full frame exceeds max_cropped_bytes");
        }
        let dir = Config::data_dir().join("frames");
        tokio::fs::create_dir_all(&dir).await?;
        let path = dir.join(format!("{run_id}.png"));
        tokio::fs::write(&path, png).await?;
        artifacts::write_timestamp(&artifacts::frame_timestamp_path(&path), captured_at_ms).await?;
        let mut hasher = Sha256::new();
        hasher.update(png);
        debug!(
            run_id,
            sha256 = %hex(&hasher.finalize()),
            bytes = png.len(),
            "stored full frame"
        );
        Ok(path.display().to_string())
    }

    async fn record_run(
        &self,
        run_id: &str,
        started_at: String,
        status: &str,
        stats: Option<&DiffStats>,
    ) -> Result<()> {
        let completed_at = crate::config::now_iso();
        let record = json!({
            "id": run_id,
            "started_at": started_at,
            "completed_at": completed_at,
            "status": status,
            "diff": stats,
        });
        self.store.append_now("capture_run", &record).await?;
        let sink = PostgresSink::new(&self.cfg);
        if let Err(e) = sink.insert_run(&record).await {
            warn!(error = %e, "postgres sink unavailable; LevelDB record retained");
            self.store
                .append_now(
                    "postgres_error",
                    &json!({"run_id": run_id, "error": e.to_string()}),
                )
                .await?;
        }
        Ok(())
    }

    async fn worker_loop(
        cfg: Config,
        store: SharedStore,
        mut rx: mpsc::Receiver<WorkItem>,
        mut config_rx: watch::Receiver<Config>,
    ) {
        let mut adapters = match ApiAdapters::new(cfg, store.clone()) {
            Ok(a) => a,
            Err(e) => {
                warn!(error = %e, "API adapters unavailable; worker stopped");
                return;
            }
        };
        while let Some(item) = rx.recv().await {
            if config_rx.has_changed().unwrap_or(false) {
                let new_cfg = config_rx.borrow_and_update().clone();
                adapters.update_config(new_cfg);
            }
            if let Err(e) = Self::process_work(&mut adapters, &store, &item).await {
                warn!(run_id = %item.run_id, error = %e, "downstream inference failed");
                let _ = store
                    .append_now(
                        "inference_error",
                        &json!({"run_id": item.run_id, "error": e.to_string()}),
                    )
                    .await;
            }
        }
    }

    async fn process_work(
        adapters: &mut ApiAdapters,
        store: &SharedStore,
        item: &WorkItem,
    ) -> Result<()> {
        let embed_disabled = item
            .skips
            .iter()
            .any(|s| s.phase == SkipPhase::Embedding && s.skipped);

        let mut texts = Vec::new();
        if self_ocr_ready(adapters, &item.skips) {
            for crop in &item.crops {
                let bytes = tokio::fs::read(&crop.path).await?;
                match adapters.ocr(&bytes, "eng").await {
                    Ok(resp) => {
                        store
                            .append_now(
                                "ocr_result",
                                &json!({
                                    "run_id": item.run_id,
                                    "text": resp.text,
                                    "confidence": resp.confidence,
                                    "language": resp.language,
                                    "crop_sha256": crop.sha256,
                                }),
                            )
                            .await?;
                        if !resp.text.trim().is_empty() {
                            texts.push(resp.text);
                        }
                    }
                    Err(e) => warn!(error = %e, "OCR call failed"),
                }
            }
        }

        if !embed_disabled && !texts.is_empty() {
            match adapters.embed(&texts).await {
                Ok(vectors) => {
                    for (i, vector) in vectors.into_iter().enumerate() {
                        let id = format!("{}:{i}", item.run_id);
                        let metadata = json!({
                            "run_id": item.run_id,
                            "timestamp": item.focus.timestamp,
                            "app": item.focus.app_key(),
                            "class": item.focus.class,
                            "workspace": item.focus.workspace_id,
                            "project_hint": item.focus.initial_title,
                        });
                        match adapters.vector_upsert(&id, &vector, &metadata).await {
                            Ok(()) => {
                                store
                                    .append_now(
                                        "embedding",
                                        &json!({
                                            "run_id": item.run_id,
                                            "id": id,
                                            "model": "configured",
                                            "dimensions": vector.len(),
                                        }),
                                    )
                                    .await?;
                            }
                            Err(e) => warn!(error = %e, "vector upsert failed"),
                        }
                    }
                }
                Err(e) => warn!(error = %e, "embedding call failed"),
            }
        }
        Ok(())
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.jobs.shutdown().await?;
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
        self.store.flush().await?;
        Ok(())
    }
}

fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    use png::{ColorType, Encoder};
    let mut buf = Vec::with_capacity(rgba.len() / 2);
    {
        let mut encoder = Encoder::new(&mut buf, width, height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(rgba)?;
    }
    Ok(buf)
}

fn hex(bytes: &[u8]) -> String {
    const H: &[u8] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

fn next_capture_delay(interval: Duration, idle_debounce_secs: u64, idle: bool) -> Duration {
    if idle {
        interval.max(Duration::from_secs(idle_debounce_secs))
    } else {
        interval
    }
}

/// Map a focus query result to a focus record plus an optional unavailability
/// reason. Only a failed query is "unavailable": no focused window is normal.
fn focus_state(result: Result<Option<FocusInfo>>) -> (FocusInfo, Option<String>) {
    match result {
        Ok(Some(focus)) => (focus, None),
        Ok(None) => (
            FocusInfo {
                timestamp: crate::config::now_iso(),
                ..Default::default()
            },
            None,
        ),
        Err(e) => {
            warn!(error = %e, "focus unavailable");
            (
                FocusInfo {
                    timestamp: crate::config::now_iso(),
                    ..Default::default()
                },
                Some(format!("focus unavailable: {e}")),
            )
        }
    }
}

fn self_ocr_ready(adapters: &ApiAdapters, skips: &[SkipDecision]) -> bool {
    adapters.ocr_enabled() && !skips.iter().any(|s| s.phase == SkipPhase::Ocr && s.skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_focused_window_is_not_unavailable() {
        let (focus, unavailable) = focus_state(Ok(None));
        assert!(!focus.timestamp.is_empty());
        assert!(unavailable.is_none());
    }

    #[test]
    fn idle_debounce_extends_delay_only_after_idle_frames() {
        let interval = Duration::from_secs(90);
        assert_eq!(next_capture_delay(interval, 0, false), interval);
        assert_eq!(next_capture_delay(interval, 0, true), interval);
        assert_eq!(
            next_capture_delay(interval, 300, false),
            Duration::from_secs(90)
        );
        assert_eq!(
            next_capture_delay(interval, 300, true),
            Duration::from_secs(300)
        );
        assert_eq!(
            next_capture_delay(interval, 30, true),
            Duration::from_secs(90)
        );
    }

    #[test]
    fn focus_query_error_is_unavailable() {
        let (_, unavailable) = focus_state(Err(anyhow::anyhow!("socket missing")));
        assert!(unavailable.unwrap().contains("socket missing"));
    }

    #[test]
    fn non_capture_skip_decisions_survive_when_capture_enforcement_is_off() {
        let mut cfg = Config::default();
        cfg.capture.enforce_skip_list = false;
        cfg.privacy.extra_skip_rules = vec![crate::config::SkipRule {
            id: "private".to_string(),
            title_regex: Some("secret".to_string()),
            skip_capture: true,
            skip_ocr: true,
            skip_embedding: true,
            skip_llm: true,
            reason: "private".to_string(),
            ..Default::default()
        }];
        let inference = FocusInference::new(&cfg).unwrap();
        let focus = FocusInfo {
            title: "secret notes".to_string(),
            ..Default::default()
        };
        let skips = inference.evaluate(&focus, &cfg);
        // `enforce_skip_list` gates capture at the call site only; the OCR and
        // embedding decisions must remain so private windows are never inferred.
        assert!(skips.iter().any(|s| s.phase == SkipPhase::Ocr && s.skipped));
        assert!(
            skips
                .iter()
                .any(|s| s.phase == SkipPhase::Embedding && s.skipped)
        );
        assert!(skips.iter().any(|s| s.phase == SkipPhase::Llm && s.skipped));
    }
}
