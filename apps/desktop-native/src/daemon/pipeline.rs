//! Capture pipeline: focus -> skip -> screenshot -> diff -> OCR -> embedding.
//!
//! One tick runs at most one capture. Network work is queued so the periodic
//! timer never waits on an API. Every stage emits time-backed LevelDB records.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::daemon::{
    capture::{CaptureResult, Screenshotter, hex_encode},
    config::Config,
    diff::{self, DiffStats, GrayImage, Rect},
    focus::{FocusInfo, SkipDecision, SkipPhase, WindowContext},
    jobs::JobScheduler,
    ports::{DaemonDeps, FocusSource, OcrResponse, SharedStore},
    records,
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
/// reuse the extracted text without another OCR request. Each entry records
/// the model that produced it so a provider/model reload never mislabels
/// cached text.
#[derive(Default)]
struct OcrCache {
    entries: HashMap<String, CachedOcr>,
    order: VecDeque<String>,
}

struct CachedOcr {
    model_id: String,
    response: OcrResponse,
}

impl OcrCache {
    fn get(&self, model_id: &str, sha256: &str) -> Option<&CachedOcr> {
        let entry = self.entries.get(sha256)?;
        (entry.model_id == model_id).then_some(entry)
    }

    fn insert(&mut self, model_id: String, sha256: String, response: OcrResponse) {
        if let Some(entry) = self.entries.get_mut(&sha256) {
            // Same crop under a new model replaces the stale entry; the
            // same model is already cached, so keep the older response.
            if entry.model_id != model_id {
                entry.model_id = model_id;
                entry.response = response;
            }
            return;
        }
        while self.entries.len() >= OCR_CACHE_CAP {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(sha256.clone());
        self.entries
            .insert(sha256, CachedOcr { model_id, response });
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

struct CapturedFrame {
    capture: CaptureResult,
    stored_frame: Option<String>,
}

struct ManifestInput<'a> {
    run_id: &'a str,
    capture: &'a CaptureResult,
    focus: &'a FocusInfo,
    window: &'a WindowContext,
    stored_frame: &'a Option<String>,
    crops: &'a [CropRecord],
    stats: &'a DiffStats,
}

struct OutcomeInput<'a> {
    run_id: &'a str,
    started_at: &'a str,
    capture: &'a CaptureResult,
    focus: &'a FocusInfo,
    skips: &'a [SkipDecision],
    stored_frame: &'a Option<String>,
    stats: &'a DiffStats,
    crops: &'a [CropRecord],
}

pub struct Pipeline {
    cfg: Config,
    deps: DaemonDeps,
    store: SharedStore,
    focus: Arc<dyn FocusSource>,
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
    /// A smart-mode wakeup received before a cancelled wait. It survives a
    /// reload so the next wait does not fall back to the heartbeat.
    trigger_pending: bool,
}

impl Pipeline {
    /// Compose with explicit dependencies. The composition root (`run.rs`,
    /// the binaries, tests) builds `DaemonDeps` once from resolved paths,
    /// clock, secrets and adapters; nothing inside the pipeline reads the
    /// environment or the system clock. The config watch sender is shared so
    /// adapters follow reloads too.
    pub fn new(
        cfg: Config,
        deps: DaemonDeps,
        store: SharedStore,
        config_tx: watch::Sender<Config>,
    ) -> Result<Self> {
        let focus = deps
            .focus
            .clone()
            .context("daemon dependencies must include a focus source")?;
        let screenshot = Screenshotter::new(&cfg, deps.clock.clone());
        let mut jobs = JobScheduler::new(cfg.clone(), deps.clone(), store.clone(), focus.clone())?;
        jobs.start();
        let (work_tx, work_rx) = mpsc::channel(8);
        let config_rx = config_tx.subscribe();
        let worker = tokio::spawn(Self::worker_loop(deps.clone(), store.clone(), work_rx));
        let (db_tx, db_rx) = mpsc::channel(32);
        let db_task = tokio::spawn(Self::db_loop(deps.clone(), store.clone(), db_rx, config_rx));
        let (trigger_rx, trigger_task) = Self::spawn_trigger_listener(&focus);
        Ok(Self {
            cfg,
            deps,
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
            trigger_pending: false,
        })
    }

    fn spawn_trigger_listener(
        focus: &Arc<dyn FocusSource>,
    ) -> (
        Option<mpsc::Receiver<()>>,
        Option<tokio::task::JoinHandle<()>>,
    ) {
        match focus.triggers() {
            Some(stream) => (Some(stream.receiver), stream.task),
            None => (None, None),
        }
    }

    /// Command channel for custom summary triggers from IPC or the CLI.
    pub fn job_commands(&self) -> mpsc::Sender<crate::daemon::jobs::JobCommand> {
        self.jobs.command_sender()
    }

    pub async fn update_config(&mut self, cfg: Config) -> Result<()> {
        self.focus.reload_config(&cfg)?;
        // No fallible step may run after the first mutation. The job
        // scheduler waits for its lock instead of failing a reload halfway.
        self.jobs.update_config(cfg.clone()).await;
        self.screenshot = Screenshotter::new(&cfg, self.deps.clock.clone());
        if let Some(task) = self.trigger_task.take() {
            task.abort();
        }
        self.trigger_rx = None;
        let (rx, task) = Self::spawn_trigger_listener(&self.focus);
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
        self.capture_tick().await
    }

    /// Wait until the next capture is due (or a smart-mode trigger arrives).
    /// This phase is safe to cancel: it only observes the schedule, so a
    /// config reload can interrupt it.
    pub async fn wait_for_slot(&mut self) {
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
        if !self.trigger_pending {
            tokio::select! {
                _ = tokio::time::sleep_until(heartbeat_at) => return,
                Some(()) = recv_trigger(&mut self.trigger_rx) => {
                    // Keep the wakeup if this wait is cancelled by a reload.
                    self.trigger_pending = true;
                }
            }
        }
        let cooldown_at = last + min_gap;
        let ready_at = cooldown_at.max(tokio::time::Instant::now());
        if ready_at < heartbeat_at {
            tokio::time::sleep_until(ready_at).await;
        }
    }

    /// Run one capture and advance the schedule. Once started it runs to
    /// completion, so a config reload never drops a capture mid-flight.
    pub async fn capture_tick(&mut self) -> Result<()> {
        self.trigger_pending = false;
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

    fn drain_triggers(&mut self) {
        if let Some(rx) = self.trigger_rx.as_mut() {
            while rx.try_recv().is_ok() {}
        }
    }

    pub async fn capture_once(&mut self) -> Result<()> {
        let run_id = Uuid::new_v4().to_string();
        let started_iso = self.deps.clock.now_iso();
        let started_ms = self.deps.clock.now_ms();
        self.last_idle = false;
        let (focus, focus_unavailable) =
            focus_state(self.deps.clock.as_ref(), self.focus.current().await);
        let window = self.focus.window_context(&focus);
        // Without a focus signal, class/title/workspace skip rules cannot be
        // evaluated. Fail closed before evaluating any rule or recording a
        // decision against empty window data, unless the user opted out.
        if let Some(reason) = focus_unavailable.as_deref()
            && self.cfg.privacy.require_focus
        {
            self.record_focus_unavailable(&run_id, &started_iso, &focus, &window, reason)
                .await?;
            warn!(reason, "focus unavailable; skipping capture (fail closed)");
            return Ok(());
        }

        // Always evaluate every phase. `enforce_skip_list` only gates whether a
        // Capture-phase skip blocks the screenshot: disabling it must not drop
        // OCR/embedding/LLM skip decisions, or a private window could be
        // inferred/uploaded without consent.
        let skips = self.focus.evaluate(&focus);
        let capture_skipped = self.cfg.capture.enforce_skip_list
            && skips
                .iter()
                .any(|s| s.phase == SkipPhase::Capture && s.skipped);

        self.store
            .append_now_json(
                "focus_observation",
                &json!({
                    "run_id": run_id,
                    "focus": &focus,
                    "window": &window,
                    "skips": &skips,
                    "focus_unavailable": focus_unavailable,
                    "process_name": self.focus.process_name(focus.pid),
                }),
            )
            .await?;

        if capture_skipped {
            info!(reason = ?skips.iter().find(|s| s.skipped).map(|s| &s.reason), "window skipped");
            self.store
                .append_now_json(
                    "capture_skipped",
                    &json!({"run_id": run_id, "skips": skips}),
                )
                .await?;
            self.record_run(&run_id, started_iso.clone(), "skipped", None)
                .await?;
            return Ok(());
        }

        let Some(frame) = self
            .capture_frame(&run_id, &started_iso, started_ms, &focus)
            .await?
        else {
            return Ok(());
        };
        let (stats, crops) = self
            .compute_diff(&run_id, &frame.capture, started_ms)
            .await?;
        self.store
            .append_now_json(
                "diff_result",
                &json!({"run_id": run_id, "stats": stats, "crops": crops}),
            )
            .await?;

        let manifest = self.build_manifest(ManifestInput {
            run_id: &run_id,
            capture: &frame.capture,
            focus: &focus,
            window: &window,
            stored_frame: &frame.stored_frame,
            crops: &crops,
            stats: &stats,
        });
        let manifest_payload = serde_json::to_value(&manifest)?;
        self.store
            .append_now_json(records::MANIFEST_EVENT, &manifest_payload)
            .await?;

        let started_at = started_iso.clone();
        self.record_run(
            &run_id,
            started_at.clone(),
            if stats.is_idle { "idle" } else { "changed" },
            Some(&stats),
        )
        .await?;
        self.record_capture_outcome(OutcomeInput {
            run_id: &run_id,
            started_at: &started_at,
            capture: &frame.capture,
            focus: &focus,
            skips: &skips,
            stored_frame: &frame.stored_frame,
            stats: &stats,
            crops: &crops,
        })
        .await?;
        Ok(())
    }

    async fn record_focus_unavailable(
        &self,
        run_id: &str,
        started_at: &str,
        focus: &FocusInfo,
        window: &WindowContext,
        reason: &str,
    ) -> Result<()> {
        self.store
            .append_now_json(
                "focus_unavailable",
                &json!({"run_id": run_id, "reason": reason}),
            )
            .await?;
        self.store
            .append_now_json(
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
            .append_now_json(
                "capture_skipped",
                &json!({"run_id": run_id, "reason": reason}),
            )
            .await?;
        self.record_run(run_id, started_at.to_string(), "skipped", None)
            .await
    }

    async fn capture_frame(
        &self,
        run_id: &str,
        started_at: &str,
        started_ms: i64,
        focus: &FocusInfo,
    ) -> Result<Option<CapturedFrame>> {
        let region = if self.cfg.capture.capture_focused_window {
            match focus.capture_region() {
                Some(region) => Some(region),
                None => {
                    let reason = "focused-window geometry unavailable";
                    self.store
                        .append_now_json(
                            "capture_skipped",
                            &json!({"run_id": run_id, "reason": reason}),
                        )
                        .await?;
                    self.record_run(run_id, started_at.to_string(), "skipped", None)
                        .await?;
                    warn!(reason, "capture skipped (fail closed)");
                    return Ok(None);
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
                .save_full_frame(run_id, &capture.png_bytes, started_ms)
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
            .append_now_json(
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
        Ok(Some(CapturedFrame {
            capture,
            stored_frame,
        }))
    }

    async fn compute_diff(
        &mut self,
        run_id: &str,
        capture: &CaptureResult,
        captured_at_ms: i64,
    ) -> Result<(DiffStats, Vec<CropRecord>)> {
        let unchanged_bytes = self.previous.is_some()
            && self.last_frame_sha.as_deref() == Some(capture.sha256.as_str());
        let (stats, crops) = if unchanged_bytes {
            (
                diff::no_change_stats(
                    capture.width,
                    capture.height,
                    &self.cfg.diff,
                    self.deps.clock.now_iso(),
                )?,
                Vec::new(),
            )
        } else {
            let gray = diff::rgba_to_gray(&capture.rgba)?;
            let current = GrayImage::new(capture.width, capture.height, gray)?;
            let (stats, crops) = match self.previous.as_ref() {
                Some(prev) if prev.width == current.width && prev.height == current.height => {
                    let stats = diff::compute(
                        prev,
                        &current,
                        &self.cfg.diff,
                        self.cfg.privacy.max_cropped_regions,
                        self.deps.clock.now_iso(),
                    )?;
                    let crops = self
                        .save_crops(
                            run_id,
                            &capture.rgba,
                            capture.width,
                            capture.height,
                            &stats.regions,
                            captured_at_ms,
                        )
                        .await?;
                    (stats, crops)
                }
                _ => {
                    // The first frame and a layout or monitor change establish a
                    // new baseline instead of failing on old geometry.
                    let mut stats = diff::compute(
                        &current,
                        &current,
                        &self.cfg.diff,
                        self.cfg.privacy.max_cropped_regions,
                        self.deps.clock.now_iso(),
                    )?;
                    stats.is_idle = false;
                    (stats, Vec::new())
                }
            };
            self.previous = Some(current);
            (stats, crops)
        };
        self.last_frame_sha = Some(capture.sha256.clone());
        Ok((stats, crops))
    }

    fn build_manifest(&self, input: ManifestInput<'_>) -> records::CaptureManifest {
        let ManifestInput {
            run_id,
            capture,
            focus,
            window,
            stored_frame,
            crops,
            stats,
        } = input;
        records::CaptureManifest {
            schema_version: records::MANIFEST_SCHEMA_VERSION,
            run_id: run_id.to_string(),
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
        }
    }

    async fn record_capture_outcome(&mut self, input: OutcomeInput<'_>) -> Result<()> {
        let OutcomeInput {
            run_id,
            started_at,
            capture,
            focus,
            skips,
            stored_frame,
            stats,
            crops,
        } = input;
        if stats.is_idle {
            self.store
                .append_now_json(
                    "idle",
                    &json!({
                        "run_id": run_id,
                        "since": self.previous.as_ref().map(|_| self.deps.clock.now_iso()),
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
                run_id,
                started_at,
                "processed",
                &ProcessingReport::default(),
                None,
            )
            .await?;
            return Ok(());
        }
        if !needs_ocr_work(&self.cfg, skips, crops) {
            // OCR is disabled or skipped, or there are no crops to read.
            record_processed(
                &self.store,
                run_id,
                started_at,
                "processed",
                &ProcessingReport::default(),
                None,
            )
            .await?;
            return Ok(());
        }
        let work = WorkItem {
            run_id: run_id.to_string(),
            started_at: started_at.to_string(),
            focus: focus.clone(),
            skips: skips.to_vec(),
            crops: crops.to_vec(),
            frame_sha256: capture.sha256.clone(),
            frame_path: stored_frame.clone(),
        };
        match self.work_tx.try_send(work) {
            Ok(()) => debug!(run_id = %run_id, "queued OCR/embedding work"),
            Err(mpsc::error::TrySendError::Full(_)) => {
                warn!("work queue full; dropping downstream inference for this frame");
                self.store
                    .append_now_json(
                        "work_dropped",
                        &json!({"run_id": run_id, "reason": "queue_full"}),
                    )
                    .await?;
                record_processed(
                    &self.store,
                    run_id,
                    started_at,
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
                    run_id,
                    started_at,
                    "failed",
                    &ProcessingReport::default(),
                    Some("queue_closed"),
                )
                .await?;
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
            let sha = hex_encode(&hasher.finalize());
            let path = self
                .deps
                .artifacts
                .write_crop(run_id, i, &png, captured_at_ms)
                .await?;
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
        let path = self
            .deps
            .artifacts
            .write_frame(run_id, png, captured_at_ms)
            .await?;
        let mut hasher = Sha256::new();
        hasher.update(png);
        debug!(
            run_id,
            sha256 = %hex_encode(&hasher.finalize()),
            bytes = png.len(),
            "stored full frame"
        );
        Ok(path)
    }

    async fn record_run(
        &self,
        run_id: &str,
        started_at: String,
        status: &str,
        stats: Option<&DiffStats>,
    ) -> Result<()> {
        let completed_at = self.deps.clock.now_iso();
        let record = json!({
            "id": run_id,
            "started_at": started_at,
            "completed_at": completed_at,
            "status": status,
            "diff": stats,
        });
        self.store.append_now_json("capture_run", &record).await?;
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
                .append_now_json(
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
        deps: DaemonDeps,
        store: SharedStore,
        mut rx: mpsc::Receiver<Value>,
        mut config_rx: watch::Receiver<Config>,
    ) {
        let mut cfg = config_rx.borrow().clone();
        while let Some(record) = rx.recv().await {
            if config_rx.has_changed().unwrap_or(false) {
                cfg = config_rx.borrow_and_update().clone();
            }
            // The environment variable is an override, not a replacement:
            // when its name is set but the secret is absent, fall back to the
            // configured URI instead of silently disabling PostgreSQL.
            let resolved_uri = cfg.database.resolved_uri(deps.secrets.as_ref());
            let sink = crate::adapters::api::PostgresSink::new(&cfg, resolved_uri);
            if let Err(e) = sink.insert_run(&record).await {
                warn!(error = %e, "postgres sink unavailable; LevelDB record retained");
                let run_id = record.get("id").and_then(Value::as_str).unwrap_or("");
                let _ = store
                    .append_now_json(
                        "postgres_error",
                        &json!({"run_id": run_id, "error": e.to_string()}),
                    )
                    .await;
            }
        }
    }

    async fn worker_loop(deps: DaemonDeps, store: SharedStore, mut rx: mpsc::Receiver<WorkItem>) {
        let mut ocr_cache = OcrCache::default();
        while let Some(item) = rx.recv().await {
            let report = Self::process_work(&deps, &store, &item, &mut ocr_cache).await;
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
        deps: &DaemonDeps,
        store: &SharedStore,
        item: &WorkItem,
        ocr_cache: &mut OcrCache,
    ) -> ProcessingReport {
        let mut report = ProcessingReport::default();
        let embed_disabled = item
            .skips
            .iter()
            .any(|s| s.phase == SkipPhase::Embedding && s.skipped);
        let ocr_ready = deps.workers.ocr.ocr_enabled()
            && !item
                .skips
                .iter()
                .any(|s| s.phase == SkipPhase::Ocr && s.skipped);
        let texts = if ocr_ready {
            collect_ocr_texts(deps, store, item, ocr_cache, &mut report).await
        } else {
            Vec::new()
        };
        if deps.workers.embeddings.embeddings_enabled() && !embed_disabled && !texts.is_empty() {
            embed_and_record(deps, store, item, &texts, &mut report).await;
        }
        report
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.jobs.shutdown()?;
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

async fn collect_ocr_texts(
    deps: &DaemonDeps,
    store: &SharedStore,
    item: &WorkItem,
    ocr_cache: &mut OcrCache,
    report: &mut ProcessingReport,
) -> Vec<String> {
    let mut texts = Vec::new();
    for crop in &item.crops {
        report.ocr_attempted += 1;
        let current_model = deps.workers.ocr.model_id();
        let (response, cached) = if let Some(entry) = ocr_cache.get(&current_model, &crop.sha256) {
            report.ocr_cached += 1;
            (Ok(entry.response.clone()), true)
        } else {
            let bytes = match deps.artifacts.read_crop(&crop.path).await {
                Ok(bytes) => bytes,
                Err(e) => {
                    report.ocr_failed += 1;
                    warn!(run_id = %item.run_id, error = %e, "reading crop failed");
                    continue;
                }
            };
            let response = deps.workers.ocr.ocr(&bytes, "eng").await;
            if let Ok(resp) = &response {
                // The adapter reports the model that actually produced
                // the text, so a reload during the call cannot mislabel
                // the cache entry or event.
                ocr_cache.insert(resp.model_id.clone(), crop.sha256.clone(), resp.clone());
            }
            (response, false)
        };
        match response {
            Ok(resp) => {
                report.ocr_succeeded += 1;
                if let Err(e) = store
                    .append_now_json(
                        "ocr_result",
                        &json!({
                            "run_id": item.run_id,
                            "frame_sha256": item.frame_sha256,
                            "frame_path": item.frame_path,
                            "text": resp.text,
                            "confidence": resp.confidence,
                            "language": resp.language,
                            "model": resp.model_id,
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
    texts
}

async fn embed_and_record(
    deps: &DaemonDeps,
    store: &SharedStore,
    item: &WorkItem,
    texts: &[String],
    report: &mut ProcessingReport,
) {
    report.embed_requests = 1;
    match deps.workers.embeddings.embed(texts).await {
        Ok(response) => {
            let model_id = response.model_id;
            for (i, vector) in response.vectors.into_iter().enumerate() {
                let id = format!("{}:{i}", item.run_id);
                if !deps.workers.vector.vector_store_enabled() {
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
                match deps.workers.vector.upsert(&id, &vector, &metadata).await {
                    Ok(()) => {
                        report.vectors_succeeded += 1;
                        if let Err(e) = store
                            .append_now_json(
                                "embedding",
                                &json!({
                                    "run_id": item.run_id,
                                    "id": id,
                                    "model": model_id,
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

async fn record_processed(
    store: &SharedStore,
    run_id: &str,
    started_at: &str,
    outcome: &str,
    report: &ProcessingReport,
    reason: Option<&str>,
) -> Result<()> {
    store
        .append_now_json(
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
fn focus_state(
    clock: &dyn crate::daemon::ports::Clock,
    result: Result<Option<FocusInfo>>,
) -> (FocusInfo, Option<String>) {
    match result {
        Ok(Some(focus)) => (focus, None),
        Ok(None) => (
            FocusInfo {
                timestamp: clock.now_iso(),
                ..Default::default()
            },
            None,
        ),
        Err(e) => {
            warn!(error = %e, "focus unavailable");
            (
                FocusInfo {
                    timestamp: clock.now_iso(),
                    ..Default::default()
                },
                Some(format!("focus unavailable: {e}")),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::artifacts::FsArtifacts;
    use crate::adapters::descriptions::FsDescriptions;
    use crate::adapters::runtime::FixedClock;
    use crate::adapters::store::Store;
    use crate::daemon::ports::{EmbeddingResponse, WorkerAdapters};
    use async_trait::async_trait;
    use std::sync::Mutex;

    struct TestOcr {
        current_model: Arc<Mutex<String>>,
        produced_model: &'static str,
    }

    #[async_trait]
    impl crate::daemon::ports::OcrClient for TestOcr {
        fn ocr_enabled(&self) -> bool {
            true
        }

        fn model_id(&self) -> String {
            self.current_model.lock().unwrap().clone()
        }

        async fn ocr(&self, _: &[u8], _: &str) -> Result<OcrResponse> {
            // A reload lands while the crop read/call is in flight: the
            // producer is the new model, while model_id() before the call
            // returned the old one.
            *self.current_model.lock().unwrap() = self.produced_model.to_string();
            Ok(OcrResponse {
                model_id: self.produced_model.to_string(),
                text: "hello".to_string(),
                confidence: 0.9,
                language: "en".to_string(),
            })
        }
    }

    struct TestEmbeddings {
        current_model: Arc<Mutex<String>>,
        produced_model: &'static str,
    }

    #[async_trait]
    impl crate::daemon::ports::EmbeddingClient for TestEmbeddings {
        fn embeddings_enabled(&self) -> bool {
            true
        }

        fn model_id(&self) -> String {
            self.current_model.lock().unwrap().clone()
        }

        async fn embed(&self, _: &[String]) -> Result<EmbeddingResponse> {
            Ok(EmbeddingResponse {
                model_id: self.produced_model.to_string(),
                vectors: vec![vec![0.1, 0.2]],
            })
        }
    }

    struct TestVector;

    #[async_trait]
    impl crate::daemon::ports::VectorSink for TestVector {
        fn vector_store_enabled(&self) -> bool {
            true
        }

        async fn upsert(&self, _: &str, _: &[f32], _: &Value) -> Result<()> {
            Ok(())
        }
    }

    struct TestLlm;

    #[async_trait]
    impl crate::daemon::ports::LlmClient for TestLlm {
        async fn llm(&self, _: Vec<Value>, _: Vec<Value>) -> Result<Value> {
            anyhow::bail!("disabled")
        }
    }

    fn test_deps(
        dir: &std::path::Path,
        ocr: Arc<TestOcr>,
        embeddings: Arc<TestEmbeddings>,
    ) -> DaemonDeps {
        DaemonDeps {
            clock: Arc::new(FixedClock(1_700_000_000_000)),
            secrets: Arc::new(crate::adapters::runtime::MapSecrets::default()),
            artifacts: Arc::new(FsArtifacts::new(dir.to_path_buf())),
            descriptions: Arc::new(FsDescriptions::new(dir)),
            workers: WorkerAdapters {
                ocr,
                embeddings,
                vector: Arc::new(TestVector),
                llm: Arc::new(TestLlm),
            },
            focus: None,
        }
    }

    fn test_item(dir: &std::path::Path) -> WorkItem {
        let crop_path = dir.join("crop.png");
        std::fs::write(&crop_path, b"png").unwrap();
        WorkItem {
            run_id: "run-1".to_string(),
            started_at: "2026-01-01T00:00:00.000Z".to_string(),
            focus: FocusInfo::default(),
            skips: Vec::new(),
            crops: vec![CropRecord {
                region: Rect {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                },
                path: crop_path,
                sha256: "crop-sha".to_string(),
                bytes: 3,
            }],
            frame_sha256: "frame-sha".to_string(),
            frame_path: None,
        }
    }

    #[tokio::test]
    async fn ocr_provenance_uses_the_returned_producing_model() {
        let dir = tempfile::TempDir::new().unwrap();
        let store: SharedStore = Arc::new(Store::open(&dir.path().join("ldb")).unwrap());
        let current = Arc::new(Mutex::new("old-model".to_string()));
        let deps = test_deps(
            dir.path(),
            Arc::new(TestOcr {
                current_model: current.clone(),
                produced_model: "new-model",
            }),
            Arc::new(TestEmbeddings {
                current_model: current.clone(),
                produced_model: "new-model",
            }),
        );
        let item = test_item(dir.path());
        let mut cache = OcrCache::default();
        let mut report = ProcessingReport::default();
        let texts = collect_ocr_texts(&deps, &store, &item, &mut cache, &mut report).await;
        assert_eq!(texts, vec!["hello".to_string()]);
        assert!(cache.get("new-model", "crop-sha").is_some());
        assert!(cache.get("old-model", "crop-sha").is_none());
        let events = store.recent_events(10).await;
        let ocr = events
            .iter()
            .find(|event| event["event_type"] == "ocr_result")
            .expect("ocr_result event");
        assert_eq!(ocr["payload"]["model"], "new-model");
    }

    #[tokio::test]
    async fn embedding_event_uses_the_returned_producing_model() {
        let dir = tempfile::TempDir::new().unwrap();
        let store: SharedStore = Arc::new(Store::open(&dir.path().join("ldb")).unwrap());
        let current = Arc::new(Mutex::new("new-model".to_string()));
        let deps = test_deps(
            dir.path(),
            Arc::new(TestOcr {
                current_model: current.clone(),
                produced_model: "new-model",
            }),
            Arc::new(TestEmbeddings {
                current_model: current.clone(),
                produced_model: "old-model",
            }),
        );
        let item = test_item(dir.path());
        let mut report = ProcessingReport::default();
        embed_and_record(&deps, &store, &item, &["hello".to_string()], &mut report).await;
        assert_eq!(report.vectors_succeeded, 1);
        let events = store.recent_events(10).await;
        let embedding = events
            .iter()
            .find(|event| event["event_type"] == "embedding")
            .expect("embedding event");
        assert_eq!(embedding["payload"]["model"], "old-model");
    }

    #[test]
    fn no_focused_window_is_not_unavailable() {
        let clock = crate::adapters::runtime::FixedClock(0);
        let (focus, unavailable) = focus_state(&clock, Ok(None));
        assert_eq!(focus.timestamp, "1970-01-01T00:00:00.000Z");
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
        let clock = crate::adapters::runtime::FixedClock(0);
        let (_, unavailable) = focus_state(&clock, Err(anyhow::anyhow!("socket missing")));
        assert!(unavailable.unwrap().contains("socket missing"));
    }

    #[test]
    fn ocr_cache_replaces_entries_after_model_change() {
        let response = |model: &str, text: &str| OcrResponse {
            model_id: model.to_string(),
            text: text.to_string(),
            confidence: 0.9,
            language: "en".to_string(),
        };
        let mut cache = OcrCache::default();
        cache.insert(
            "old-model".to_string(),
            "sha".to_string(),
            response("old-model", "old"),
        );
        assert!(cache.get("old-model", "sha").is_some());
        // A different model must miss and then re-cache over the old entry.
        assert!(cache.get("new-model", "sha").is_none());
        cache.insert(
            "new-model".to_string(),
            "sha".to_string(),
            response("new-model", "new"),
        );
        let hit = cache.get("new-model", "sha").expect("new model cached");
        assert_eq!(hit.response.text, "new");
        assert!(cache.get("old-model", "sha").is_none());
        assert_eq!(cache.entries.len(), 1);
    }
}
