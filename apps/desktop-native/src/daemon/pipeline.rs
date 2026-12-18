//! Capture pipeline: focus -> skip -> screenshot -> diff -> OCR -> embedding.
//!
//! One tick runs at most one capture. Network work is queued so the periodic
//! timer never waits on an API. Every stage emits time-backed LevelDB records.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    time::Duration,
};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::daemon::{
    api::{ApiAdapters, OcrResponse, PostgresSink},
    artifacts,
    capture::Screenshotter,
    config::Config,
    diff::{self, DiffStats, GrayImage, Rect},
    focus::{FocusInference, FocusInfo, SkipDecision, SkipPhase, process_name, window_context},
    jobs::JobScheduler,
    records,
    store::SharedStore,
};

#[derive(Debug, Clone)]
pub struct WorkItem {
    pub run_id: String,
    pub started_at: String,
    pub focus: FocusInfo,
    pub skips: Vec<SkipDecision>,
    pub crops: Vec<CropRecord>,
    pub frame_sha256: String,
    pub frame_path: Option<String>,
}

/// Downstream work performed for one captured frame. Counts are recorded in
/// `capture_processed` so the activity bar knows a capture is finished.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct ProcessingReport {
    pub ocr_attempted: usize,
    pub ocr_cached: usize,
    pub ocr_succeeded: usize,
    pub ocr_failed: usize,
    pub embed_requests: usize,
    pub embed_failed: usize,
    pub vectors_attempted: usize,
    pub vectors_succeeded: usize,
    pub vectors_failed: usize,
}

impl ProcessingReport {
    fn failed(&self) -> bool {
        self.ocr_failed > 0 || self.embed_failed > 0 || self.vectors_failed > 0
    }
}

const OCR_CACHE_CAP: usize = 256;

/// Small bounded cache of OCR results keyed by crop SHA-256. Repeated crops
/// reuse the extracted text without another OCR request.
#[derive(Default)]
struct OcrCache {
    entries: HashMap<String, OcrResponse>,
    order: VecDeque<String>,
}

impl OcrCache {
    fn get(&self, sha256: &str) -> Option<&OcrResponse> {
        self.entries.get(sha256)
    }

    fn insert(&mut self, sha256: String, response: OcrResponse) {
        if self.entries.contains_key(&sha256) {
            return;
        }
        while self.entries.len() >= OCR_CACHE_CAP {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(sha256.clone());
        self.entries.insert(sha256, response);
    }
}

/// Whether a changed capture needs the downstream worker. Embeddings only
/// consume OCR text, so without allowed OCR work the capture is already
/// complete (no network calls are made).
fn needs_ocr_work(cfg: &Config, skips: &[SkipDecision], crops: &[CropRecord]) -> bool {
    cfg.ocr.enabled
        && !crops.is_empty()
        && !skips.iter().any(|s| s.phase == SkipPhase::Ocr && s.skipped)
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
    last_frame_sha: Option<String>,
    work_tx: mpsc::Sender<WorkItem>,
    config_tx: watch::Sender<Config>,
    worker: Option<tokio::task::JoinHandle<()>>,
    db_tx: mpsc::Sender<Value>,
    db_task: Option<tokio::task::JoinHandle<()>>,
    jobs: JobScheduler,
    next_tick: tokio::time::Instant,
    last_capture: Option<tokio::time::Instant>,
    last_idle: bool,
    trigger: String,
    trigger_rx: Option<mpsc::Receiver<()>>,
    trigger_task: Option<tokio::task::JoinHandle<()>>,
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
            config_rx.clone(),
        ));
        let (db_tx, db_rx) = mpsc::channel(32);
        let db_task = tokio::spawn(Self::db_loop(store.clone(), db_rx, config_rx));
        let (trigger_rx, trigger_task) = Self::spawn_trigger_listener(&cfg);
        Ok(Self {
            cfg,
            store,
            focus,
            screenshot,
            previous: None,
            last_frame_sha: None,
            work_tx,
            config_tx,
            worker: Some(worker),
            db_tx,
            db_task: Some(db_task),
            jobs,
            next_tick: tokio::time::Instant::now(),
            last_capture: None,
            last_idle: false,
            trigger: "manual".to_string(),
            trigger_rx,
            trigger_task,
        })
    }

    fn spawn_trigger_listener(
        cfg: &Config,
    ) -> (
        Option<mpsc::Receiver<()>>,
        Option<tokio::task::JoinHandle<()>>,
    ) {
        if cfg.capture.mode != "smart" {
            return (None, None);
        }
        let (tx, rx) = mpsc::channel(8);
        let instance = cfg.daemon.instance.clone();
        let task = tokio::spawn(crate::daemon::hypr_events::listen(instance, tx));
        (Some(rx), Some(task))
    }

    /// Command channel for custom summary triggers from IPC or the CLI.
    pub fn job_commands(&self) -> mpsc::Sender<crate::daemon::jobs::JobCommand> {
        self.jobs.command_sender()
    }

    pub async fn update_config(&mut self, cfg: Config) -> Result<()> {
        self.focus.from_config_mut(&cfg)?;
        self.screenshot = Screenshotter::new(&cfg);
        self.jobs.update_config(cfg.clone())?;
        if let Some(task) = self.trigger_task.take() {
            task.abort();
        }
        self.trigger_rx = None;
        let (rx, task) = Self::spawn_trigger_listener(&cfg);
        self.trigger_rx = rx;
        self.trigger_task = task;
        self.cfg = cfg;
        let _ = self.config_tx.send(self.cfg.clone());
        Ok(())
    }

    /// Wait for a capture slot, then run one capture. Interval mode uses the
    /// configured period. Smart mode wakes on Hyprland window events with a
    /// minimum cooldown and falls back to a maximum heartbeat.
    pub async fn tick(&mut self) -> Result<()> {
        self.wait_for_slot().await;
        self.trigger = if self.cfg.capture.mode == "smart" {
            "smart".to_string()
        } else {
            "interval".to_string()
        };
        let result = self.capture_once().await;
        self.last_capture = Some(tokio::time::Instant::now());
        self.drain_triggers();
        if self.cfg.capture.mode != "smart" {
            let delay = next_capture_delay(
                self.cfg.capture.interval(),
                self.cfg.capture.idle_debounce_secs,
                self.last_idle,
            )
            .min(Duration::from_secs(86_400));
            self.next_tick = tokio::time::Instant::now() + delay;
        }
        result
    }

    async fn wait_for_slot(&mut self) {
        if self.cfg.capture.mode != "smart" {
            tokio::time::sleep_until(self.next_tick).await;
            return;
        }
        let Some(last) = self.last_capture else {
            return;
        };
        let min_gap = Duration::from_secs(self.cfg.capture.smart_min_interval_secs.max(1));
        let heartbeat_gap = smart_heartbeat_delay(
            self.cfg.capture.smart_max_interval_secs,
            self.cfg.capture.idle_debounce_secs,
            self.last_idle,
        );
        let heartbeat_at = last + heartbeat_gap;
        if tokio::time::Instant::now() >= heartbeat_at {
            return;
        }
        let cooldown_at = last + min_gap;
        tokio::select! {
            _ = tokio::time::sleep_until(heartbeat_at) => return,
            Some(()) = recv_trigger(&mut self.trigger_rx) => {}
        }
        let ready_at = cooldown_at.max(tokio::time::Instant::now());
        if ready_at < heartbeat_at {
            tokio::time::sleep_until(ready_at).await;
        }
    }

    fn drain_triggers(&mut self) {
        if let Some(rx) = self.trigger_rx.as_mut() {
            while rx.try_recv().is_ok() {}
        }
    }

    pub async fn capture_once(&mut self) -> Result<()> {
        let run_id = Uuid::new_v4().to_string();
        let started = chrono::Utc::now();
        self.last_idle = false;
        let (focus, focus_unavailable) = focus_state(self.focus.current());
        let window = window_context(&focus);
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
                        "window": window,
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
                    "window": window,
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
        let stored_frame = if matches!(
            self.cfg.privacy.retention_mode.as_str(),
            "full_frame" | "curated"
        ) {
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

        let unchanged_bytes = self.previous.is_some()
            && self.last_frame_sha.as_deref() == Some(capture.sha256.as_str());
        let (stats, crops) = if unchanged_bytes {
            (
                diff::no_change_stats(capture.width, capture.height, &self.cfg.diff)?,
                Vec::new(),
            )
        } else {
            let gray = diff::rgba_to_gray(&capture.rgba)?;
            let current = GrayImage::new(capture.width, capture.height, gray)?;
            let baseline = self
                .previous
                .as_ref()
                .is_none_or(|prev| prev.width != current.width || prev.height != current.height);
            let (stats, crops) = if baseline {
                let mut stats = diff::compute(
                    &current,
                    &current,
                    &self.cfg.diff,
                    self.cfg.privacy.max_cropped_regions,
                )?;
                // The first frame and a layout or monitor change establish a
                // new baseline instead of failing on old geometry.
                stats.is_idle = false;
                (stats, Vec::new())
            } else {
                let prev = self.previous.as_ref().expect("baseline checked");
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
            };
            self.previous = Some(current);
            (stats, crops)
        };
        self.last_frame_sha = Some(capture.sha256.clone());

        self.store
            .append_now(
                "diff_result",
                &json!({"run_id": run_id, "stats": stats, "crops": crops}),
            )
            .await?;

        let manifest = records::CaptureManifest {
            schema_version: records::MANIFEST_SCHEMA_VERSION,
            run_id: run_id.clone(),
            captured_at: capture.timestamp.clone(),
            trigger: self.trigger.clone(),
            focus: focus.clone(),
            window: window.clone(),
            original: records::OriginalImage {
                width: capture.width,
                height: capture.height,
                sha256: capture.sha256.clone(),
                bytes: capture.png_bytes.len(),
                stored: stored_frame.is_some(),
                path: stored_frame.clone(),
                retention_mode: self.cfg.privacy.retention_mode.clone(),
            },
            crops: crops
                .iter()
                .map(|crop| records::ManifestCrop {
                    region: crop.region.clone(),
                    path: crop.path.display().to_string(),
                    sha256: crop.sha256.clone(),
                    bytes: crop.bytes,
                })
                .collect(),
            diff: stats.clone(),
        };
        self.store
            .append_now(records::MANIFEST_EVENT, &manifest)
            .await?;

        let started_at = started.to_rfc3339();
        self.record_run(
            &run_id,
            started_at.clone(),
            if stats.is_idle { "idle" } else { "changed" },
            Some(&stats),
        )
        .await?;

        if stats.is_idle {
            self.store
                .append_now(
                    "idle",
                    &json!({
                        "run_id": run_id,
                        "since": self.previous.as_ref().map(|_| crate::daemon::config::now_iso()),
                        "changed_pixels": stats.changed_pixels,
                        "changed_ratio": stats.changed_ratio,
                        "threshold": self.cfg.diff.idle_changed_ratio,
                    }),
                )
                .await?;
            info!(run_id = %run_id, "idle: no meaningful diff");
            self.last_idle = true;
            // An idle frame has no downstream work, so it is complete now.
            record_processed(
                &self.store,
                &run_id,
                &started_at,
                "processed",
                &ProcessingReport::default(),
                None,
            )
            .await?;
        } else if !needs_ocr_work(&self.cfg, &skips, &crops) {
            // OCR is disabled or skipped, or there are no crops to read.
            record_processed(
                &self.store,
                &run_id,
                &started_at,
                "processed",
                &ProcessingReport::default(),
                None,
            )
            .await?;
        } else {
            let work = WorkItem {
                run_id: run_id.clone(),
                started_at: started_at.clone(),
                focus,
                skips: skips.clone(),
                crops: crops.clone(),
                frame_sha256: capture.sha256.clone(),
                frame_path: stored_frame.clone(),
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
                    record_processed(
                        &self.store,
                        &run_id,
                        &started_at,
                        "dropped",
                        &ProcessingReport::default(),
                        Some("queue_full"),
                    )
                    .await?;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    warn!("work queue closed");
                    record_processed(
                        &self.store,
                        &run_id,
                        &started_at,
                        "failed",
                        &ProcessingReport::default(),
                        Some("queue_closed"),
                    )
                    .await?;
                }
            }
        }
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

    /// Persist the full screenshot only when the user selects
    /// `retention_mode = full_frame` or `curated`. Returns the stored path.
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
        let completed_at = crate::daemon::config::now_iso();
        let record = json!({
            "id": run_id,
            "started_at": started_at,
            "completed_at": completed_at,
            "status": status,
            "diff": stats,
        });
        self.store.append_now("capture_run", &record).await?;
        // PostgreSQL writes run on a bounded background queue so a slow or
        // unavailable database never blocks screenshot capture.
        if let Err(error) = self.db_tx.try_send(record) {
            let reason = match error {
                mpsc::error::TrySendError::Full(_) => "postgres write queue full",
                mpsc::error::TrySendError::Closed(_) => "postgres writer stopped",
            };
            warn!(
                run_id,
                reason, "postgres write dropped; LevelDB record retained"
            );
            self.store
                .append_now(
                    "postgres_error",
                    &json!({"run_id": run_id, "error": reason}),
                )
                .await?;
        }
        Ok(())
    }

    /// Background PostgreSQL writer. One bounded queue item at a time keeps
    /// capture latency independent of database latency.
    async fn db_loop(
        store: SharedStore,
        mut rx: mpsc::Receiver<Value>,
        mut config_rx: watch::Receiver<Config>,
    ) {
        let mut cfg = config_rx.borrow().clone();
        while let Some(record) = rx.recv().await {
            if config_rx.has_changed().unwrap_or(false) {
                cfg = config_rx.borrow_and_update().clone();
            }
            let sink = PostgresSink::new(&cfg);
            if let Err(e) = sink.insert_run(&record).await {
                warn!(error = %e, "postgres sink unavailable; LevelDB record retained");
                let run_id = record.get("id").and_then(Value::as_str).unwrap_or("");
                let _ = store
                    .append_now(
                        "postgres_error",
                        &json!({"run_id": run_id, "error": e.to_string()}),
                    )
                    .await;
            }
        }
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
        let mut ocr_cache = OcrCache::default();
        while let Some(item) = rx.recv().await {
            if config_rx.has_changed().unwrap_or(false) {
                let new_cfg = config_rx.borrow_and_update().clone();
                adapters.update_config(new_cfg);
            }
            let report = Self::process_work(&mut adapters, &store, &item, &mut ocr_cache).await;
            let (outcome, reason) = if report.failed() {
                ("failed", Some("one or more downstream calls failed"))
            } else {
                ("processed", None)
            };
            if let Err(e) = record_processed(
                &store,
                &item.run_id,
                &item.started_at,
                outcome,
                &report,
                reason,
            )
            .await
            {
                warn!(run_id = %item.run_id, error = %e, "could not record processing outcome");
            }
        }
    }

    async fn process_work(
        adapters: &mut ApiAdapters,
        store: &SharedStore,
        item: &WorkItem,
        ocr_cache: &mut OcrCache,
    ) -> ProcessingReport {
        let mut report = ProcessingReport::default();
        let embed_disabled = item
            .skips
            .iter()
            .any(|s| s.phase == SkipPhase::Embedding && s.skipped);

        let mut texts = Vec::new();
        if self_ocr_ready(adapters, &item.skips) {
            for crop in &item.crops {
                report.ocr_attempted += 1;
                let (response, cached) = if let Some(resp) = ocr_cache.get(&crop.sha256) {
                    report.ocr_cached += 1;
                    (Ok(resp.clone()), true)
                } else {
                    let bytes = match tokio::fs::read(&crop.path).await {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            report.ocr_failed += 1;
                            warn!(run_id = %item.run_id, error = %e, "reading crop failed");
                            continue;
                        }
                    };
                    let response = adapters.ocr(&bytes, "eng").await;
                    if let Ok(resp) = &response {
                        ocr_cache.insert(crop.sha256.clone(), resp.clone());
                    }
                    (response, false)
                };
                match response {
                    Ok(resp) => {
                        report.ocr_succeeded += 1;
                        if let Err(e) = store
                            .append_now(
                                "ocr_result",
                                &json!({
                                    "run_id": item.run_id,
                                    "frame_sha256": item.frame_sha256,
                                    "frame_path": item.frame_path,
                                    "text": resp.text,
                                    "confidence": resp.confidence,
                                    "language": resp.language,
                                    "crop_sha256": crop.sha256,
                                    "crop_path": crop.path.display().to_string(),
                                    "region": crop.region,
                                    "cached": cached,
                                }),
                            )
                            .await
                        {
                            warn!(run_id = %item.run_id, error = %e, "could not record OCR result");
                        }
                        if !resp.text.trim().is_empty() {
                            texts.push(resp.text);
                        }
                    }
                    Err(e) => {
                        report.ocr_failed += 1;
                        warn!(error = %e, "OCR call failed");
                    }
                }
            }
        }

        if adapters.embeddings_enabled() && !embed_disabled && !texts.is_empty() {
            report.embed_requests = 1;
            match adapters.embed(&texts).await {
                Ok(vectors) => {
                    for (i, vector) in vectors.into_iter().enumerate() {
                        let id = format!("{}:{i}", item.run_id);
                        if !adapters.vector_store_enabled() {
                            // Embeddings are only persisted through the vector
                            // store; report the stage as unconfigured rather
                            // than failed so processing can finish.
                            continue;
                        }
                        report.vectors_attempted += 1;
                        let metadata = json!({
                            "run_id": item.run_id,
                            "timestamp": item.focus.timestamp,
                            "app": item.focus.app_key(),
                            "class": item.focus.class,
                            "title": item.focus.title,
                            "workspace": item.focus.workspace_id,
                            "project_hint": item.focus.initial_title,
                            "text": texts.get(i).cloned().unwrap_or_default(),
                            "frame_sha256": item.frame_sha256,
                            "frame_path": item.frame_path,
                        });
                        match adapters.vector_upsert(&id, &vector, &metadata).await {
                            Ok(()) => {
                                report.vectors_succeeded += 1;
                                if let Err(e) = store
                                    .append_now(
                                        "embedding",
                                        &json!({
                                            "run_id": item.run_id,
                                            "id": id,
                                            "model": "configured",
                                            "dimensions": vector.len(),
                                        }),
                                    )
                                    .await
                                {
                                    warn!(run_id = %item.run_id, error = %e, "could not record embedding");
                                }
                            }
                            Err(e) => {
                                report.vectors_failed += 1;
                                warn!(error = %e, "vector upsert failed");
                            }
                        }
                    }
                }
                Err(e) => {
                    report.embed_failed = 1;
                    warn!(error = %e, "embedding call failed");
                }
            }
        }
        report
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.jobs.shutdown().await?;
        if let Some(task) = self.trigger_task.take() {
            task.abort();
        }
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
        if let Some(db_task) = self.db_task.take() {
            db_task.abort();
        }
        self.store.flush().await?;
        Ok(())
    }
}

async fn record_processed(
    store: &SharedStore,
    run_id: &str,
    started_at: &str,
    outcome: &str,
    report: &ProcessingReport,
    reason: Option<&str>,
) -> Result<()> {
    store
        .append_now(
            "capture_processed",
            &json!({
                "run_id": run_id,
                "started_at": started_at,
                "outcome": outcome,
                "reason": reason,
                "processing": report,
            }),
        )
        .await?;
    Ok(())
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

fn smart_heartbeat_delay(max_secs: u64, idle_debounce_secs: u64, idle: bool) -> Duration {
    let heartbeat = Duration::from_secs(max_secs.max(1));
    if idle {
        heartbeat.max(Duration::from_secs(idle_debounce_secs))
    } else {
        heartbeat
    }
}

async fn recv_trigger(rx: &mut Option<mpsc::Receiver<()>>) -> Option<()> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Map a focus query result to a focus record plus an optional unavailability
/// reason. Only a failed query is "unavailable": no focused window is normal.
fn focus_state(result: Result<Option<FocusInfo>>) -> (FocusInfo, Option<String>) {
    match result {
        Ok(Some(focus)) => (focus, None),
        Ok(None) => (
            FocusInfo {
                timestamp: crate::daemon::config::now_iso(),
                ..Default::default()
            },
            None,
        ),
        Err(e) => {
            warn!(error = %e, "focus unavailable");
            (
                FocusInfo {
                    timestamp: crate::daemon::config::now_iso(),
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
        cfg.privacy.extra_skip_rules = vec![crate::daemon::config::SkipRule {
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
