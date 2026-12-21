//! Scheduled LLM jobs: project inference, summaries with curation, capture
//! descriptions, advisory memory patterns, and retention cleanup.
//!
//! Jobs run on separate timers and are no-ops until their endpoints or
//! schedules are configured. Every run is logged to LevelDB with timings,
//! model metadata, and status. Capture never waits on a job.

use anyhow::Result;
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, Notify, mpsc},
    task::JoinHandle,
};
use tracing::{info, warn};

use crate::daemon::ports::{DaemonDeps, FocusSource};
use crate::daemon::{
    config::Config,
    cron::CronSchedule,
    curation,
    focus::{FocusInfo, SkipPhase},
    insight,
    ports::SharedStore,
    records,
};

/// Tail length for job event reads: bounded in-memory cache size.
const TAIL_CAP: usize = crate::daemon::ports::EVENT_TAIL_CAP;

/// How often the cron sweep checks for due summary schedules. Multiple ticks
/// inside one minute are deduplicated by the last-fired minute.
const SUMMARY_TICK: Duration = Duration::from_secs(15);

/// Commands accepted by a running scheduler (from IPC or the CLI).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobCommand {
    Summarize { minutes: u32, reason: String },
}

pub struct JobScheduler {
    cfg: Arc<Mutex<Config>>,
    deps: DaemonDeps,
    store: SharedStore,
    /// The pipeline's live focus handle. LLM jobs evaluate per-phase skip
    /// rules through it, so a config reload changes their policy too.
    focus: Arc<dyn FocusSource>,
    handles: Vec<JoinHandle<()>>,
    cancel: Arc<Notify>,
    command_tx: mpsc::Sender<JobCommand>,
}

impl JobScheduler {
    /// Compose from config plus the injected daemon dependencies. Job tasks
    /// never read the environment or the system clock directly. `focus` is
    /// the same handle the capture loop uses, so both see one skip policy.
    pub fn new(
        cfg: Config,
        deps: DaemonDeps,
        store: SharedStore,
        focus: Arc<dyn FocusSource>,
    ) -> Result<Self> {
        let (command_tx, command_rx) = mpsc::channel(8);
        let mut scheduler = Self {
            cfg: Arc::new(Mutex::new(cfg)),
            deps,
            store,
            focus,
            handles: Vec::new(),
            cancel: Arc::new(Notify::new()),
            command_tx,
        };
        scheduler.start_commands(command_rx);
        Ok(scheduler)
    }

    pub fn command_sender(&self) -> mpsc::Sender<JobCommand> {
        self.command_tx.clone()
    }

    pub async fn update_config(&mut self, cfg: Config) {
        *self.cfg.lock().await = cfg;
    }

    fn start_commands(&mut self, mut command_rx: mpsc::Receiver<JobCommand>) {
        let cancel = self.cancel.clone();
        let cfg = self.cfg.clone();
        let deps = self.deps.clone();
        let store = self.store.clone();
        let focus = self.focus.clone();
        self.handles.push(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel.notified() => break,
                    command = command_rx.recv() => {
                        let Some(command) = command else { break };
                        match command {
                            JobCommand::Summarize { minutes, reason } => {
                                let c = cfg.lock().await.clone();
                                if !crate::daemon::providers::llm_configured(&c.llm, deps.metadata.as_ref()) {
                                    warn!(reason, minutes, "custom summary ignored: llm provider not configured");
                                    continue;
                                }
                                info!(reason, minutes, "custom summary triggered");
                                if let Err(e) = run_summary_range(
                                    &c,
                                    &deps,
                                    &store,
                                    focus.as_ref(),
                                    "custom",
                                    minutes,
                                )
                                .await
                                {
                                    warn!(error = %e, "custom summary job failed");
                                    record_job_error(&deps, &store, "custom_summary", &e).await;
                                }
                            }
                        }
                    }
                }
            }
        }));
    }

    pub fn start(&mut self) {
        let cancel = self.cancel.clone();
        let cfg = self.cfg.clone();
        let deps = self.deps.clone();
        let store = self.store.clone();
        self.handles.push(spawn_project_job(
            cancel.clone(),
            cfg.clone(),
            deps.clone(),
            store.clone(),
            self.focus.clone(),
        ));
        self.handles.push(spawn_summary_job(
            cancel.clone(),
            cfg.clone(),
            deps.clone(),
            store.clone(),
            self.focus.clone(),
        ));
        self.handles.push(spawn_memory_job(
            cancel.clone(),
            cfg.clone(),
            deps.clone(),
            store.clone(),
        ));
        self.handles.push(spawn_description_job(
            cancel.clone(),
            cfg.clone(),
            deps.clone(),
            store.clone(),
            self.focus.clone(),
        ));
        self.handles
            .push(spawn_retention_job(cancel, cfg, deps, store));
    }

    pub fn shutdown(&mut self) -> Result<()> {
        self.cancel.notify_waiters();
        for handle in self.handles.drain(..) {
            handle.abort();
        }
        Ok(())
    }
}

fn spawn_project_job(
    cancel: Arc<Notify>,
    cfg: Arc<Mutex<Config>>,
    deps: DaemonDeps,
    store: SharedStore,
    focus: Arc<dyn FocusSource>,
) -> JoinHandle<()> {
    // Project inference: rules run without an LLM, AI inference needs one.
    tokio::spawn(async move {
        loop {
            let (active, period) = {
                let c = cfg.lock().await;
                let active = project_job_active(&c, deps.metadata.as_ref());
                (
                    active,
                    Duration::from_secs(c.project_tracking.inference_interval_secs.max(60)),
                )
            };
            let wait = job_wait(active, period);
            tokio::select! {
                _ = tokio::time::sleep(wait) => {
                    let c = cfg.lock().await.clone();
                    if !project_job_active(&c, deps.metadata.as_ref()) { continue; }
                    if let Err(e) = run_project_inference(&c, &deps, &store, focus.as_ref()).await {
                        warn!(error = %e, "project inference job failed");
                        let _ = store
                            .append_now_json("inference_error", &json!({
                                "error": e.to_string(),
                                "job": "project_inference",
                            }))
                            .await;
                    }
                }
                _ = cancel.notified() => break,
            }
        }
    })
}

fn spawn_summary_job(
    cancel: Arc<Notify>,
    cfg: Arc<Mutex<Config>>,
    deps: DaemonDeps,
    store: SharedStore,
    focus: Arc<dyn FocusSource>,
) -> JoinHandle<()> {
    // Summary cron sweep: hourly, daily and weekly schedules with custom
    // cron expressions and a fixed UTC offset.
    tokio::spawn(async move {
        let mut last_fired: HashMap<&'static str, i64> = HashMap::new();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(SUMMARY_TICK) => {
                    let c = cfg.lock().await.clone();
                    if !crate::daemon::providers::llm_configured(&c.llm, deps.metadata.as_ref()) { continue; }
                    let now_ms = deps.clock.now_ms();
                    let now = chrono::DateTime::from_timestamp_millis(now_ms)
                        .unwrap_or(chrono::DateTime::UNIX_EPOCH);
                    let minute_key = now_ms / 60_000;
                    let schedules: [(&'static str, bool, &str, u32); 3] = [
                        ("hourly", c.summaries.hourly_enabled, &c.summaries.hourly_cron, 60),
                        ("daily", c.summaries.daily_enabled, &c.summaries.daily_cron, 1_440),
                        ("weekly", c.summaries.weekly_enabled, &c.summaries.weekly_cron, 10_080),
                    ];
                    for (kind, enabled, expression, minutes) in schedules {
                        if !enabled || last_fired.get(kind) == Some(&minute_key) {
                            continue;
                        }
                        let Ok(schedule) = CronSchedule::parse(expression) else {
                            continue;
                        };
                        if !schedule.matches(now, c.summaries.timezone_offset_minutes) {
                            continue;
                        }
                        last_fired.insert(kind, minute_key);
                        if let Err(e) =
                            run_summary_range(&c, &deps, &store, focus.as_ref(), kind, minutes).await
                        {
                            warn!(error = %e, kind, "summary job failed");
                            record_job_error(&deps, &store, &format!("{kind}_summary"), &e)
                                .await;
                        }
                    }
                }
                _ = cancel.notified() => break,
            }
        }
    })
}

fn spawn_memory_job(
    cancel: Arc<Notify>,
    cfg: Arc<Mutex<Config>>,
    deps: DaemonDeps,
    store: SharedStore,
) -> JoinHandle<()> {
    // Advisory memory pattern job.
    tokio::spawn(async move {
        loop {
            let wait = {
                let c = cfg.lock().await;
                job_wait(
                    c.memory.enabled,
                    Duration::from_secs(c.memory.interval_secs.max(60)),
                )
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {
                    let c = cfg.lock().await.clone();
                    if !c.memory.enabled { continue; }
                    if let Err(e) = run_memory_job(&c, &deps, &store).await {
                        warn!(error = %e, "memory pattern job failed");
                        record_job_error(&deps, &store, "memory", &e).await;
                    }
                }
                _ = cancel.notified() => break,
            }
        }
    })
}

fn spawn_description_job(
    cancel: Arc<Notify>,
    cfg: Arc<Mutex<Config>>,
    deps: DaemonDeps,
    store: SharedStore,
    focus: Arc<dyn FocusSource>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let wait = {
                let c = cfg.lock().await;
                let interval = Duration::from_secs(c.capture_descriptions.interval_secs.max(60));
                job_wait(c.capture_descriptions.enabled, interval)
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {
                    // Re-read after the sleep; a Settings toggle during a
                    // disabled 60s wake must be honored immediately.
                    let c = cfg.lock().await.clone();
                    if !c.capture_descriptions.enabled || !crate::daemon::providers::llm_configured(&c.llm, deps.metadata.as_ref()) {
                        continue;
                    }
                    if let Err(e) =
                        run_capture_descriptions(&c, &deps, &store, focus.as_ref()).await
                    {
                        warn!(error = %e, "capture description job failed");
                        record_job_error(&deps, &store, "capture_descriptions", &e).await;
                    }
                }
                _ = cancel.notified() => break,
            }
        }
    })
}

fn spawn_retention_job(
    cancel: Arc<Notify>,
    cfg: Arc<Mutex<Config>>,
    deps: DaemonDeps,
    store: SharedStore,
) -> JoinHandle<()> {
    // Retention cleanup runs regardless of whether LLM endpoints are set.
    tokio::spawn(async move {
        loop {
            let c = cfg.lock().await.clone();
            match prune_expired(&c, &deps, &store).await {
                Ok((events, dirs, files, vectors))
                    if events > 0 || dirs > 0 || files > 0 || vectors > 0 =>
                {
                    info!(
                        events,
                        dirs,
                        files,
                        vectors,
                        retention_days = c.privacy.retention_days,
                        crop_ttl_hours = c.privacy.crop_ttl_hours,
                        "retention cleanup removed old data"
                    );
                    if let Err(e) = store
                        .append_now_json(
                            "retention_prune",
                            &json!({
                                "events_deleted": events,
                                "artifact_dirs_deleted": dirs,
                                "artifact_files_deleted": files,
                                "vector_records_deleted": vectors,
                                "retention_days": c.privacy.retention_days,
                                "crop_ttl_hours": c.privacy.crop_ttl_hours,
                            }),
                        )
                        .await
                    {
                        warn!(error = %e, "logging retention cleanup failed");
                    }
                }
                Ok(_) => {}
                Err(e) => warn!(error = %e, "retention cleanup failed"),
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(900)) => {}
                _ = cancel.notified() => break,
            }
        }
    })
}

async fn record_job_error(
    deps: &DaemonDeps,
    store: &SharedStore,
    job: &str,
    error: &anyhow::Error,
) {
    let _ = store
        .append_json(
            "inference_error",
            deps.clock.now_ms(),
            &json!({
                "timestamp": deps.clock.now_iso(),
                "job": job,
                "error": error.to_string(),
            }),
        )
        .await;
}

fn project_job_active(cfg: &Config, metadata: &dyn crate::daemon::ports::ModelMetadata) -> bool {
    cfg.project_tracking.enabled
        && (!cfg.project_tracking.predefined_rules.is_empty()
            || (cfg.project_tracking.ai_enabled
                && crate::daemon::providers::llm_configured(&cfg.llm, metadata)))
}

/// Longest sleep for a disabled job. Keeps config reloads responsive without
/// polling when the job is active.
fn job_wait(active: bool, period: Duration) -> Duration {
    if active {
        period
    } else {
        period.min(Duration::from_secs(60))
    }
}

/// Remove expired log events plus crop directories, full-frame files and
/// local vector records. Returns
/// `(events, artifact_dirs, artifact_files, vector_records)`.
pub async fn prune_expired(
    cfg: &Config,
    deps: &DaemonDeps,
    store: &SharedStore,
) -> Result<(usize, usize, usize, usize)> {
    let now_ms = deps.clock.now_ms();
    let cutoff_ms = event_cutoff_ms(now_ms, cfg.privacy.retention_days);
    let crop_cutoff = crop_cutoff_ms(
        now_ms,
        cfg.privacy.retention_days,
        cfg.privacy.crop_ttl_hours,
    );
    let events = store.prune_before(cutoff_ms).await?;
    // The artifact adapter owns every filesystem delete; the core passes
    // cutoffs only.
    let dirs = deps.artifacts.prune_crops(crop_cutoff).await?;
    let files = deps.artifacts.prune_frames(cutoff_ms).await?;
    let vectors = if cfg.vector_store.enabled && cfg.vector_store.adapter == "local" {
        deps.artifacts
            .prune_vectors(&cfg.vector_store.collection, cutoff_ms)
            .await?
    } else {
        0
    };
    Ok((events, dirs, files, vectors))
}

fn event_cutoff_ms(now_ms: i64, retention_days: u32) -> i64 {
    now_ms - i64::from(retention_days) * 86_400_000
}

fn crop_cutoff_ms(now_ms: i64, retention_days: u32, crop_ttl_hours: u32) -> i64 {
    let retention_ms = i64::from(retention_days) * 86_400_000;
    let ttl_ms = i64::from(crop_ttl_hours.max(1)) * 3_600_000;
    now_ms - retention_ms.min(ttl_ms)
}

/// Plain model text from direct (string/array/object) or OpenAI-compatible
/// (`choices[0].message.content`) responses.
fn llm_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(llm_text)
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            if let Some(choices) = map.get("choices").and_then(Value::as_array) {
                let text = choices
                    .iter()
                    .filter_map(|choice| choice.get("message").or_else(|| choice.get("text")))
                    .map(|message| {
                        message
                            .get("content")
                            .map(llm_text)
                            .unwrap_or_else(|| llm_text(message))
                    })
                    .filter(|part| !part.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.trim().is_empty() {
                    return text;
                }
            }
            for key in ["content", "summary", "text", "description", "message"] {
                if let Some(inner) = map.get(key) {
                    let text = llm_text(inner);
                    if !text.trim().is_empty() {
                        return text;
                    }
                }
            }
            value.to_string()
        }
        other => other.to_string(),
    }
}

/// Parse JSON from model text, tolerating markdown code fences and prose
/// wrapped around a single JSON value.
fn parse_json_text(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    let unfenced = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .unwrap_or(trimmed);
    let unfenced = unfenced.strip_suffix("```").unwrap_or(unfenced).trim();
    if let Ok(value) = serde_json::from_str::<Value>(unfenced) {
        return Some(value);
    }
    let start = unfenced.find(['{', '['])?;
    let end = unfenced.rfind(['}', ']'])?;
    (end >= start)
        .then(|| serde_json::from_str::<Value>(&unfenced[start..=end]).ok())
        .flatten()
}

/// Parse the JSON payload out of an LLM response (direct or OpenAI-wrapped).
fn llm_json(response: &Value) -> Value {
    if response.is_array() {
        return response.clone();
    }
    let text = llm_text(response);
    parse_json_text(&text).unwrap_or_else(|| response.clone())
}

/// Render an epoch-ms value as RFC 3339. A pathological `ms` falls back to the
/// epoch rather than the wall clock, so output stays deterministic.
fn iso_at(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or(chrono::DateTime::UNIX_EPOCH)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Extract a readable summary and optional highlight list from a direct or
/// OpenAI-wrapped model response.
fn extract_summary_reply(response: &Value) -> (Value, String, Vec<String>) {
    let parsed = llm_json(response);
    let mut summary = if let Some(text) = parsed.get("summary").and_then(Value::as_str) {
        text.trim().to_string()
    } else if let Some(text) = parsed.get("content").and_then(Value::as_str) {
        text.trim().to_string()
    } else if let Some(text) = parsed.get("description").and_then(Value::as_str) {
        text.trim().to_string()
    } else if let Some(text) = parsed.as_str() {
        text.trim().to_string()
    } else {
        llm_text(response).trim().to_string()
    };
    if summary.starts_with('{') || summary.starts_with('[') {
        // Avoid persisting a JSON blob as the summary text.
        summary = llm_text(response).trim().to_string();
        if summary.starts_with('{') || summary.starts_with('[') {
            summary.clear();
        }
    }
    let highlights = parsed
        .get("highlights")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|item| item.trim())
                .filter(|item| !item.is_empty())
                .take(8)
                .map(|item| item.chars().take(200).collect::<String>())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    (parsed, summary, highlights)
}

fn extract_project_reply(parsed: &Value, raw: &Value) -> Option<(String, f32, String)> {
    let name = parsed
        .get("project")
        .and_then(|project| {
            project
                .get("name")
                .or_else(|| project.as_str().map(|_| project))
        })
        .and_then(Value::as_str)
        .or_else(|| parsed.get("name").and_then(Value::as_str))
        .or_else(|| parsed.get("project_name").and_then(Value::as_str))
        .or_else(|| raw.pointer("/name").and_then(Value::as_str))?
        .trim();
    if name.is_empty() {
        return None;
    }
    let confidence = parsed
        .get("confidence")
        .and_then(Value::as_f64)
        .or_else(|| raw.pointer("/confidence").and_then(Value::as_f64))
        .unwrap_or(0.0)
        .clamp(0.0, 1.0) as f32;
    let reason = parsed
        .get("reason")
        .and_then(Value::as_str)
        .or_else(|| parsed.get("evidence").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .chars()
        .take(300)
        .collect::<String>();
    Some((name.to_string(), confidence, reason))
}

/// Whether a window's rules allow its context to reach an LLM. Capture, OCR
/// and embedding have separate phases, so a rule can skip only the LLM phase;
/// every prompt path must consult this before including a run.
fn llm_allowed(focus: &dyn crate::daemon::ports::SkipPolicy, info: &FocusInfo) -> bool {
    !focus.evaluate_phase(info, SkipPhase::Llm).skipped
}

async fn run_project_inference(
    cfg: &Config,
    deps: &DaemonDeps,
    store: &SharedStore,
    focus: &dyn crate::daemon::ports::SkipPolicy,
) -> Result<()> {
    let now_ms = deps.clock.now_ms();
    let window_secs = (cfg.project_tracking.inference_interval_secs.max(60) * 3).max(3_600);
    let start_ms = now_ms - (window_secs.min(86_400).min(i64::MAX as u64) as i64) * 1_000;
    let events = store.recent_events(TAIL_CAP).await;
    let threshold = cfg.project_tracking.threshold;

    if let Some(found) = insight::match_project_rules(cfg, &events, start_ms, now_ms) {
        let accepted = found.confidence >= threshold;
        store
            .append_now_json(
                "project_inference",
                &json!({
                    "timestamp": deps.clock.now_iso(),
                    "name": found.name,
                    "project": { "name": found.name },
                    "confidence": found.confidence,
                    "reason": found.reason,
                    "source": "rule",
                    "model": Value::Null,
                    "threshold": threshold,
                    "accepted": accepted,
                    "match_count": found.match_count,
                    "evidence_run_ids": found.evidence_run_ids,
                    "window_start": iso_at(start_ms),
                }),
            )
            .await?;
        info!(project = %found.name, confidence = found.confidence, accepted, "project rule matched");
        return Ok(());
    }

    if !(cfg.project_tracking.ai_enabled
        && crate::daemon::providers::llm_configured(&cfg.llm, deps.metadata.as_ref()))
    {
        return Ok(());
    }
    let context = insight::project_prompt_context(&events, start_ms, now_ms, |run| {
        llm_allowed(focus, &run.focus)
    });
    if context.trim().is_empty() {
        return Ok(());
    }
    let messages = vec![
        json!({
            "role": "system",
            "content": "Infer the active work project from the provided screen-capture context. Return JSON only: {\"name\": string, \"confidence\": number between 0 and 1, \"reason\": string}. Do not invent context that is not present."
        }),
        json!({
            "role": "user",
            "content": format!("Recent capture context:\n{context}")
        }),
    ];
    let raw = deps.workers.llm.llm(messages, Vec::new()).await?;
    let parsed = llm_json(&raw);
    let Some((name, confidence, reason)) = extract_project_reply(&parsed, &raw) else {
        warn!("project inference response had no usable project name");
        return Ok(());
    };
    let accepted = confidence >= threshold;
    store
        .append_now_json(
            "project_inference",
            &json!({
                "timestamp": deps.clock.now_iso(),
                "name": name,
                "project": { "name": name },
                "confidence": confidence,
                "reason": reason,
                "source": "ai",
                "model": cfg.llm.model,
                "threshold": threshold,
                "accepted": accepted,
                "window_start": iso_at(start_ms),
            }),
        )
        .await?;
    info!(project = %name, confidence, accepted, "project inference complete");
    Ok(())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct CurationCounts {
    kept: usize,
    deleted: usize,
    skipped: usize,
}

fn curation_active(cfg: &Config) -> bool {
    cfg.privacy.retention_mode == "curated" && cfg.summaries.curation_enabled
}

/// Apply model-proposed curation decisions only for runs that were included
/// in the prompt. Unknown ids are never acted on.
async fn apply_summary_curation(
    cfg: &Config,
    deps: &DaemonDeps,
    store: &SharedStore,
    runs: &[insight::SummaryRun],
    included_run_ids: &[String],
    parsed: &Value,
) -> CurationCounts {
    let mut counts = CurationCounts::default();
    let decisions = curation::parse_decisions(parsed);
    if decisions.is_empty() {
        return counts;
    }
    for decision in decisions {
        if !included_run_ids.iter().any(|id| id == &decision.run_id) {
            // Model referenced a run that was not in bounded prompt context.
            counts.skipped += 1;
            continue;
        }
        let Some(run) = runs.iter().find(|run| run.run_id == decision.run_id) else {
            counts.skipped += 1;
            continue;
        };
        let path = if run.original_stored {
            run.raw_original_path.as_deref().map(Path::new)
        } else {
            None
        };
        match curation::apply_decision(
            cfg,
            deps.clock.as_ref(),
            deps.artifacts.as_ref(),
            store.as_ref(),
            curation::CurationRequest {
                run_id: &decision.run_id,
                action: decision.action,
                reason: &decision.reason,
                path,
                model: &cfg.llm.model,
            },
        )
        .await
        {
            Ok(outcome) => match outcome.as_str() {
                "deleted" | "deleted_missing_file" => counts.deleted += 1,
                "kept" => counts.kept += 1,
                _ => counts.skipped += 1,
            },
            Err(e) => {
                warn!(run_id = %decision.run_id, error = %e, "curation decision failed safely");
                counts.skipped += 1;
            }
        }
    }
    counts
}

fn summary_messages(
    period: &str,
    start_ms: i64,
    end_ms: i64,
    runs: &[insight::SummaryRun],
    context: &insight::PromptContext,
    adaptive: bool,
) -> Vec<Value> {
    let curation_rules = if adaptive {
        "\nFor curation, add a \"runs\" array with one entry per run id you want to decide: {\"run_id\": string, \"decision\": \"keep\" or \"delete\", \"reason\": string}. Only use run ids present in the context. Keep runs that show decisions, code, documentation, errors or project milestones. Delete duplicates, routine screens and low-information frames."
    } else {
        ""
    };
    let system = format!(
        "You summarize personal work activity for a Hyprland screen-memory log. Use only the provided context. Include concrete app/window names, timestamps and outcomes. Return JSON only with keys: summary (string), highlights (array of short strings){}. Never include secrets.",
        if adaptive {
            ", runs (array of curation decisions)"
        } else {
            ""
        }
    );
    let user = format!(
        "Period: {period}\nRange: {} to {}\nUseful captures: {}\nCuration decisions requested: {}\n{}\nContext (newest truncated to budget):\n{}",
        iso_at(start_ms),
        iso_at(end_ms),
        runs.len(),
        adaptive,
        curation_rules,
        context.text
    );
    vec![
        json!({ "role": "system", "content": system }),
        json!({ "role": "user", "content": user }),
    ]
}

/// Run one summary over the trailing `minutes` window. Automatic schedules
/// use hourly/daily/weekly windows; custom triggers pass their own length.
pub async fn run_summary_range(
    cfg: &Config,
    deps: &DaemonDeps,
    store: &SharedStore,
    focus: &dyn crate::daemon::ports::SkipPolicy,
    period: &str,
    minutes: u32,
) -> Result<()> {
    let minutes = minutes.clamp(1, 43_200);
    let end_ms = deps.clock.now_ms();
    let start_ms = end_ms - i64::from(minutes) * 60_000;
    let events = store.recent_events(TAIL_CAP).await;
    // Filter before the prompt, the run counts and curation: a run whose rules
    // disable LLM context must never be summarized or curated.
    let runs =
        insight::summary_runs_allowed(&events, start_ms, end_ms, cfg.summaries.max_runs, |run| {
            llm_allowed(focus, &run.focus)
        });
    if runs.is_empty() {
        info!(
            period,
            minutes, "summary skipped: no changed captures in range"
        );
        return Ok(());
    }
    let context = insight::summary_prompt_context(
        &runs,
        cfg.summaries.max_context_chars,
        cfg.summaries.include_ocr_text,
        cfg.summaries.include_diff_regions,
    );
    if context.included_run_ids.is_empty() {
        info!(
            period,
            minutes, "summary skipped: no context fit the prompt budget"
        );
        return Ok(());
    }
    let adaptive = curation_active(cfg);
    let groups = insight::activity_summaries(&runs, 24, cfg.summaries.include_ocr_text);
    let messages = summary_messages(period, start_ms, end_ms, &runs, &context, adaptive);
    let response = deps.workers.llm.llm(messages, Vec::new()).await?;
    let (parsed, summary_text, highlights) = extract_summary_reply(&response);
    if summary_text.is_empty() {
        anyhow::bail!("summary response had no summary text");
    }
    let counts = if adaptive {
        apply_summary_curation(cfg, deps, store, &runs, &context.included_run_ids, &parsed).await
    } else {
        CurationCounts::default()
    };
    let mut payload = json!({
        "period": period,
        "generated_at": deps.clock.now_iso(),
        "starts_at": iso_at(start_ms),
        "ends_at": iso_at(end_ms),
        "content": summary_text,
        "highlights": highlights,
        "model": cfg.llm.model,
        "prompt_version": "summary_v2",
        "run_count": runs.len(),
        "context_run_count": context.included_run_ids.len(),
        "context_truncated": context.truncated,
        "minutes": minutes,
        "activity_groups": groups,
        "curation": {
            "enabled": adaptive,
            "kept": counts.kept,
            "deleted": counts.deleted,
            "skipped": counts.skipped,
        },
    });
    if let Some(usage) = response
        .get("usage")
        .filter(|u| u.is_object() || u.is_number())
    {
        payload["token_usage"] = usage.clone();
    }
    store.append_now_json("summary", &payload).await?;
    info!(
        period,
        minutes,
        runs = runs.len(),
        kept = counts.kept,
        deleted = counts.deleted,
        "summary complete"
    );
    Ok(())
}

async fn run_memory_job(cfg: &Config, deps: &DaemonDeps, store: &SharedStore) -> Result<()> {
    let now_ms = deps.clock.now_ms();
    let lookback_days = cfg.memory.lookback_days.max(1);
    let start_ms = now_ms - i64::from(lookback_days) * 86_400_000;
    let events = store.recent_events(TAIL_CAP).await;
    let (patterns, run_count) = insight::analyze_memory_patterns(
        &events,
        start_ms,
        now_ms,
        cfg.summaries.timezone_offset_minutes,
        cfg.memory.min_runs,
        cfg.memory.min_confidence,
    );
    if patterns.is_empty() {
        return Ok(());
    }
    let summary_count = insight::count_events_in_window(&events, "summary", start_ms, now_ms);
    store
        .append_now_json(
            "memory_insight",
            &json!({
                "generated_at": deps.clock.now_iso(),
                "window_start": iso_at(start_ms),
                "window_end": iso_at(now_ms),
                "lookback_days": lookback_days,
                "patterns": patterns,
                "run_count": run_count,
                "summary_count": summary_count,
                "min_runs": cfg.memory.min_runs,
                "min_confidence": cfg.memory.min_confidence,
                "source": "heuristic",
                "advisory": true,
            }),
        )
        .await?;
    info!(
        patterns = patterns.len(),
        run_count, summary_count, "memory patterns updated"
    );
    Ok(())
}

/// The longest OCR text sent for one run, so a batch stays a bounded prompt.
const MAX_OCR_CHARS: usize = 800;

/// One run to caption: its id, when it happened, and the text OCR read.
struct CaptionCandidate {
    run_id: String,
    timestamp: String,
    ocr_text: String,
}

/// Collect the recent changed runs that have OCR text and no caption yet.
/// Captions may exist in LevelDB events (older runs) or in the shared
/// `capture_descriptions.json` store (user and AI edits). `allow` receives the
/// focused window from each run's capture manifest so LLM-phase skip rules are
/// honored before any OCR text becomes a candidate.
fn caption_candidates(
    events: &[Value],
    cfg: &Config,
    now_ms: i64,
    existing_descriptions: &std::collections::HashSet<String>,
    allow: impl Fn(&FocusInfo) -> bool,
) -> Vec<CaptionCandidate> {
    let cutoff = now_ms - i64::from(cfg.capture_descriptions.lookback_hours) * 3_600_000;
    // The manifest carries the focused window of each run. Join it by run id
    // from the same event tail; a run without a manifest keeps the previous
    // behavior (it is captioned).
    let mut focus_by_run: HashMap<&str, FocusInfo> = HashMap::new();
    for event in events {
        if event.get("event_type").and_then(Value::as_str) != Some(records::MANIFEST_EVENT) {
            continue;
        }
        let Some(payload) = event.get("payload") else {
            continue;
        };
        let Some(id) = payload.get("run_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(focus) = payload
            .get("focus")
            .and_then(|value| serde_json::from_value::<FocusInfo>(value.clone()).ok())
        else {
            continue;
        };
        focus_by_run.insert(id, focus);
    }
    let mut text_by_run: std::collections::HashMap<&str, String> = Default::default();
    let mut described: std::collections::HashSet<String> = existing_descriptions.clone();
    let mut runs: Vec<(&str, &str)> = Vec::new();
    for event in events {
        let kind = event
            .get("event_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let payload = event.get("payload");
        match kind {
            "capture_run" => {
                if payload
                    .and_then(|p| p.get("status"))
                    .and_then(Value::as_str)
                    != Some("changed")
                {
                    continue;
                }
                let Some(id) = payload.and_then(|p| p.get("id")).and_then(Value::as_str) else {
                    continue;
                };
                let at = event.get("timestamp").and_then(Value::as_str).unwrap_or("");
                let ms = chrono::DateTime::parse_from_rfc3339(at)
                    .map(|t| t.timestamp_millis())
                    .unwrap_or(0);
                if ms >= cutoff {
                    runs.push((id, at));
                }
            }
            "ocr_result" => {
                if let (Some(id), Some(text)) = (
                    payload
                        .and_then(|p| p.get("run_id"))
                        .and_then(Value::as_str),
                    payload.and_then(|p| p.get("text")).and_then(Value::as_str),
                ) {
                    let entry = text_by_run.entry(id).or_default();
                    if !entry.is_empty() {
                        entry.push(' ');
                    }
                    entry.push_str(text.trim());
                }
            }
            "capture_description" => {
                if let Some(id) = payload
                    .and_then(|p| p.get("run_id"))
                    .and_then(Value::as_str)
                {
                    described.insert(id.to_string());
                }
            }
            _ => {}
        }
    }
    runs.into_iter()
        .rev()
        .filter(|(id, _)| !described.contains(*id))
        .filter(|(id, _)| focus_by_run.get(id).is_none_or(&allow))
        .filter_map(|(id, at)| {
            let text = text_by_run.remove(id)?;
            if text.trim().is_empty() {
                return None;
            }
            Some(CaptionCandidate {
                run_id: id.to_string(),
                timestamp: at.to_string(),
                ocr_text: text.chars().take(MAX_OCR_CHARS).collect(),
            })
        })
        .take(cfg.capture_descriptions.batch_size)
        .collect()
}

/// Read the captions from the model's reply: a direct array, an object with
/// a `descriptions` array, or an OpenAI-compatible completion whose message
/// content holds that JSON.
fn parse_captions(response: &Value) -> Vec<(String, String)> {
    let parsed = if response.is_array() || response.get("descriptions").is_some() {
        response.clone()
    } else {
        let text = llm_text(response);
        parse_json_text(&text).unwrap_or_else(|| response.clone())
    };
    let items = parsed
        .as_array()
        .cloned()
        .or_else(|| {
            parsed
                .get("descriptions")
                .and_then(Value::as_array)
                .cloned()
        })
        .unwrap_or_default();
    items
        .iter()
        .filter_map(|item| {
            let run_id = item.get("run_id").and_then(Value::as_str)?;
            let description = item.get("description").and_then(Value::as_str)?;
            let description = description.trim();
            if description.is_empty() {
                return None;
            }
            Some((run_id.to_string(), description.to_string()))
        })
        .collect()
}

async fn run_capture_descriptions(
    cfg: &Config,
    deps: &DaemonDeps,
    store: &SharedStore,
    focus: &dyn crate::daemon::ports::SkipPolicy,
) -> Result<()> {
    let events = store.recent_events(TAIL_CAP).await;
    let existing = deps.descriptions.known_run_ids().await?;
    let candidates = caption_candidates(&events, cfg, deps.clock.now_ms(), &existing, |info| {
        llm_allowed(focus, info)
    });
    if candidates.is_empty() {
        return Ok(());
    }
    let items: Vec<Value> = candidates
        .iter()
        .map(|candidate| {
            json!({
                "run_id": candidate.run_id,
                "timestamp": candidate.timestamp,
                "ocr_text": candidate.ocr_text,
            })
        })
        .collect();
    let messages = vec![
        json!({
            "role": "system",
            "content": "You caption short screen-capture sessions for a personal activity log. \
        For each item, write one short sentence (max 20 words) saying what the person was doing, \
        from the OCR text alone. Do not invent details. Reply with a JSON array of \
        {\"run_id\": string, \"description\": string} and nothing else."
        }),
        json!({ "role": "user", "content": serde_json::to_string(&items)? }),
    ];
    let response = deps.workers.llm.llm(messages, Vec::new()).await?;
    let captions = parse_captions(&response);
    let known: std::collections::HashSet<&str> =
        candidates.iter().map(|c| c.run_id.as_str()).collect();
    let mut written = 0;
    for (run_id, description) in captions {
        if !known.contains(run_id.as_str()) {
            continue;
        }
        if !deps
            .descriptions
            .save_ai_caption(&run_id, &description)
            .await?
        {
            continue;
        }
        store
            .append_now_json(
                "capture_description",
                &json!({
                    "run_id": run_id,
                    "description": description,
                    "source": "ai",
                    "model": cfg.llm.model,
                }),
            )
            .await?;
        written += 1;
    }
    info!(
        written,
        candidates = candidates.len(),
        "capture descriptions complete"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::runtime::{FixedClock, MapSecrets};
    use crate::daemon::test_support::{InMemoryArtifacts, InMemoryDescriptions, InMemoryStore};

    /// Fixed 'now' for deterministic candidate windows.
    pub(crate) const NOW_MS: i64 = 1_700_000_000_000;

    /// Deterministic dependencies for job tests: fixed clock, temp data dir,
    /// no-op secrets and disabled inference workers.
    pub(crate) fn test_deps() -> DaemonDeps {
        use crate::daemon::ports::{EmbeddingClient, OcrClient, RunSink, VectorSink};
        use async_trait::async_trait;

        #[derive(Default)]
        struct DisabledWorkers;

        #[async_trait]
        impl OcrClient for DisabledWorkers {
            fn ocr_enabled(&self) -> bool {
                false
            }
            fn model_id(&self) -> String {
                "disabled".to_string()
            }
            async fn ocr(&self, _: &[u8], _: &str) -> Result<crate::daemon::ports::OcrResponse> {
                anyhow::bail!("disabled")
            }
        }
        #[async_trait]
        impl EmbeddingClient for DisabledWorkers {
            fn embeddings_enabled(&self) -> bool {
                false
            }
            fn model_id(&self) -> String {
                "disabled".to_string()
            }
            async fn embed(&self, _: &[String]) -> Result<crate::daemon::ports::EmbeddingResponse> {
                anyhow::bail!("disabled")
            }
        }
        #[async_trait]
        impl VectorSink for DisabledWorkers {
            fn vector_store_enabled(&self) -> bool {
                false
            }
            async fn upsert(&self, _: &str, _: &[f32], _: &Value) -> Result<()> {
                anyhow::bail!("disabled")
            }
        }
        #[async_trait]
        impl crate::daemon::ports::LlmClient for DisabledWorkers {
            async fn llm(&self, _: Vec<Value>, _: Vec<Value>) -> Result<Value> {
                anyhow::bail!("disabled")
            }
        }
        #[async_trait]
        impl crate::daemon::ports::ScreenCapture for DisabledWorkers {
            async fn capture(
                &self,
                _: Option<crate::daemon::capture::CaptureRegion>,
            ) -> Result<crate::daemon::capture::CaptureResult> {
                anyhow::bail!("disabled")
            }
        }
        #[async_trait]
        impl RunSink for DisabledWorkers {
            async fn insert_run(&self, _: &Value) -> Result<()> {
                Ok(())
            }
        }

        DaemonDeps {
            clock: Arc::new(FixedClock(1_700_000_000_000)),
            secrets: Arc::new(MapSecrets::default()),
            artifacts: Arc::new(InMemoryArtifacts::new()),
            descriptions: Arc::new(InMemoryDescriptions::new()),
            metadata: Arc::new(crate::daemon::providers::EmbeddedCatalog),
            runs: Arc::new(DisabledWorkers),
            screenshots: Arc::new(DisabledWorkers),
            images: Arc::new(crate::daemon::test_support::InMemoryImages),
            workers: crate::daemon::ports::WorkerAdapters {
                ocr: Arc::new(DisabledWorkers),
                embeddings: Arc::new(DisabledWorkers),
                vector: Arc::new(DisabledWorkers),
                llm: Arc::new(DisabledWorkers),
            },
            focus: None,
        }
    }

    fn event(kind: &str, at: &str, payload: Value) -> Value {
        json!({ "event_type": kind, "timestamp": at, "payload": payload })
    }

    /// RFC 3339 rendering of NOW_MS for deterministic candidate windows.
    fn now_iso() -> String {
        iso_at(NOW_MS)
    }

    /// RFC 333 rendering 48 hours before NOW_MS.
    fn old_iso() -> String {
        iso_at(NOW_MS - 48 * 3_600_000)
    }

    #[test]
    fn candidates_are_recent_changed_runs_with_text_and_no_caption() {
        let cfg = Config::default();
        let now = now_iso();
        let old = old_iso();
        let events = vec![
            event(
                "capture_run",
                &old,
                json!({"id": "old", "status": "changed"}),
            ),
            event("capture_run", &now, json!({"id": "a", "status": "changed"})),
            event("capture_run", &now, json!({"id": "b", "status": "changed"})),
            event("capture_run", &now, json!({"id": "idle", "status": "idle"})),
            event("capture_run", &now, json!({"id": "c", "status": "changed"})),
            event("ocr_result", &now, json!({"run_id": "a", "text": "hello"})),
            event("ocr_result", &now, json!({"run_id": "a", "text": "world"})),
            event(
                "ocr_result",
                &now,
                json!({"run_id": "old", "text": "stale"}),
            ),
            event(
                "capture_description",
                &now,
                json!({"run_id": "b", "description": "done"}),
            ),
        ];
        let candidates = caption_candidates(&events, &cfg, NOW_MS, &Default::default(), |_| true);
        let ids: Vec<_> = candidates.iter().map(|c| c.run_id.as_str()).collect();
        assert_eq!(ids, ["a"]);
        assert_eq!(candidates[0].ocr_text, "hello world");
    }

    #[test]
    fn candidates_are_capped_by_batch_size() {
        let mut cfg = Config::default();
        cfg.capture_descriptions.batch_size = 1;
        let now = now_iso();
        let events = vec![
            event("capture_run", &now, json!({"id": "a", "status": "changed"})),
            event("capture_run", &now, json!({"id": "b", "status": "changed"})),
            event("ocr_result", &now, json!({"run_id": "a", "text": "one"})),
            event("ocr_result", &now, json!({"run_id": "b", "text": "two"})),
        ];
        // Newest first: b comes before a.
        let candidates = caption_candidates(&events, &cfg, NOW_MS, &Default::default(), |_| true);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].run_id, "b");
    }

    #[test]
    fn captions_parse_from_arrays_and_wrapped_objects() {
        let array = json!([{"run_id": "a", "description": " Wrote code "}]);
        assert_eq!(parse_captions(&array), [("a".into(), "Wrote code".into())]);
        let wrapped = json!({"descriptions": [{"run_id": "b", "description": "Read mail"}]});
        assert_eq!(parse_captions(&wrapped), [("b".into(), "Read mail".into())]);
        let junk =
            json!([{"run_id": "c"}, {"description": "no id"}, {"run_id": "d", "description": ""}]);
        assert!(parse_captions(&junk).is_empty());
    }

    #[test]
    fn existing_json_descriptions_are_not_recaptioned() {
        let cfg = Config::default();
        let now = now_iso();
        let events = vec![
            event("capture_run", &now, json!({"id": "a", "status": "changed"})),
            event("ocr_result", &now, json!({"run_id": "a", "text": "hello"})),
        ];
        let existing = ["a".to_string()].into_iter().collect();
        assert!(caption_candidates(&events, &cfg, NOW_MS, &existing, |_| true).is_empty());
    }

    #[tokio::test]
    async fn ai_captions_use_the_shared_json_store_and_keep_user_edits() {
        use crate::daemon::ports::DescriptionStore as _;
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::adapters::descriptions::FsDescriptions::new(dir.path());
        std::fs::write(
            dir.path()
                .join(crate::adapters::descriptions::CAPTURE_DESCRIPTIONS_FILE),
            r#"{"a":{"runId":"a","description":"mine","source":"user","updatedAt":"now"}}"#,
        )
        .unwrap();
        assert!(!store.save_ai_caption("a", "model text").await.unwrap());
        assert!(store.save_ai_caption("b", "model text").await.unwrap());
        let data = crate::adapters::descriptions::load_at::<serde_json::Map<String, Value>>(
            &dir.path()
                .join(crate::adapters::descriptions::CAPTURE_DESCRIPTIONS_FILE),
        );
        assert_eq!(data["a"]["description"], "mine");
        assert_eq!(data["b"]["description"], "model text");
        assert_eq!(data["b"]["source"], "ai");
    }

    #[test]
    fn captions_parse_from_openai_wrapped_content() {
        let content = "```json\n[{\"run_id\":\"a\",\"description\":\"Edited code\"}]\n```";
        let response = json!({
            "choices": [{ "message": { "role": "assistant", "content": content } }]
        });
        assert_eq!(
            parse_captions(&response),
            [("a".to_string(), "Edited code".to_string())]
        );
    }

    #[test]
    fn project_and_summary_text_extract_from_openai_content() {
        let wrapped = json!({
            "choices": [{ "message": { "content": "{\"name\":\"demo\",\"confidence\":0.8,\"reason\":\"tests\"}" } }]
        });
        let parsed = llm_json(&wrapped);
        assert_eq!(parsed["name"], "demo");
        assert_eq!(parsed["confidence"], 0.8);
        let text_response = json!({
            "choices": [{ "message": { "content": "Hourly summary text" } }]
        });
        assert_eq!(llm_text(&text_response), "Hourly summary text");
    }

    #[test]
    fn disabled_jobs_wake_at_least_once_a_minute() {
        assert_eq!(
            job_wait(false, Duration::from_secs(3600)),
            Duration::from_secs(60)
        );
        assert_eq!(
            job_wait(true, Duration::from_secs(3600)),
            Duration::from_secs(3600)
        );
    }

    /// Focus source backed by the real skip policy, so a test rule can disable
    /// only the LLM phase for one class exactly like a configured skip rule.
    struct RuleFocusSource {
        policy: crate::daemon::focus::SkipPolicy,
    }

    impl RuleFocusSource {
        fn with_llm_skip(class_regex: &str) -> Self {
            let mut cfg = Config::default();
            cfg.privacy.extra_skip_rules = vec![crate::daemon::config::SkipRule {
                id: "no-llm".to_string(),
                class_regex: Some(class_regex.to_string()),
                skip_llm: true,
                reason: "llm context disabled".to_string(),
                ..Default::default()
            }];
            Self {
                policy: crate::daemon::focus::SkipPolicy::from_config(&cfg).unwrap(),
            }
        }
    }

    #[async_trait::async_trait]
    impl crate::daemon::ports::FocusQuery for RuleFocusSource {
        async fn current(&self) -> Result<Option<FocusInfo>> {
            Ok(None)
        }
    }

    impl crate::daemon::ports::SkipPolicy for RuleFocusSource {
        fn evaluate(&self, focus: &FocusInfo) -> Vec<crate::daemon::focus::SkipDecision> {
            self.policy.evaluate_all(focus, "1970-01-01T00:00:00.000Z")
        }

        fn evaluate_phase(
            &self,
            focus: &FocusInfo,
            phase: SkipPhase,
        ) -> crate::daemon::focus::SkipDecision {
            self.policy
                .evaluate(focus, phase, "1970-01-01T00:00:00.000Z")
        }
    }

    impl crate::daemon::ports::WindowContextSource for RuleFocusSource {}
    impl crate::daemon::ports::FocusTriggers for RuleFocusSource {}
    impl crate::daemon::ports::FocusConfig for RuleFocusSource {}

    fn manifest_event(run_id: &str, at: &str, class: &str) -> Value {
        use crate::daemon::diff::{DiffAlgorithm, DiffStats};
        use crate::daemon::focus::WindowContext;
        use crate::daemon::records::{CaptureManifest, OriginalImage};
        event(
            records::MANIFEST_EVENT,
            at,
            serde_json::to_value(CaptureManifest {
                schema_version: records::MANIFEST_SCHEMA_VERSION,
                run_id: run_id.to_string(),
                captured_at: at.to_string(),
                trigger: "interval".to_string(),
                focus: FocusInfo {
                    timestamp: at.to_string(),
                    class: class.to_string(),
                    title: format!("{class} title"),
                    initial_title: format!("{class} title"),
                    workspace_id: 1,
                    pid: 1,
                    ..Default::default()
                },
                window: WindowContext::default(),
                original: OriginalImage {
                    width: 10,
                    height: 10,
                    sha256: "sha".to_string(),
                    bytes: 1,
                    stored: false,
                    path: None,
                    retention_mode: "cropped_diff".to_string(),
                },
                crops: Vec::new(),
                diff: DiffStats {
                    algorithm: DiffAlgorithm::AbsDiff,
                    width: 10,
                    height: 10,
                    threshold: 12,
                    changed_pixels: 10,
                    changed_ratio: 0.1,
                    components: 1,
                    is_idle: false,
                    regions: Vec::new(),
                    computed_at: at.to_string(),
                },
            })
            .unwrap(),
        )
    }

    #[test]
    fn llm_phase_skip_excludes_runs_from_summary_and_project_context() {
        let now = now_iso();
        let focus = RuleFocusSource::with_llm_skip("^blocked$");
        let events = vec![
            manifest_event("allowed", &now, "dev.zed.Zed"),
            manifest_event("blocked", &now, "blocked"),
            event(
                "ocr_result",
                &now,
                json!({"run_id": "allowed", "text": "visible text"}),
            ),
            event(
                "ocr_result",
                &now,
                json!({"run_id": "blocked", "text": "private text"}),
            ),
        ];
        let start = NOW_MS - 3_600_000;
        let end = NOW_MS + 1;

        let runs = insight::summary_runs_allowed(&events, start, end, 10, |run| {
            llm_allowed(&focus, &run.focus)
        });
        let ids: Vec<_> = runs.iter().map(|run| run.run_id.as_str()).collect();
        assert_eq!(ids, ["allowed"]);
        let context = insight::summary_prompt_context(&runs, 10_000, true, true);
        assert_eq!(context.included_run_ids, ["allowed"]);
        assert!(context.text.contains("visible text"));
        assert!(!context.text.contains("private text"));

        let project = insight::project_prompt_context(&events, start, end, |run| {
            llm_allowed(&focus, &run.focus)
        });
        assert!(project.contains("dev.zed.Zed"));
        assert!(!project.contains("blocked"));
        assert!(!project.contains("private text"));
    }

    #[test]
    fn llm_phase_skip_excludes_runs_from_caption_candidates() {
        let cfg = Config::default();
        let now = now_iso();
        let focus = RuleFocusSource::with_llm_skip("^blocked$");
        let events = vec![
            manifest_event("allowed", &now, "dev.zed.Zed"),
            manifest_event("blocked", &now, "blocked"),
            event(
                "capture_run",
                &now,
                json!({"id": "allowed", "status": "changed"}),
            ),
            event(
                "capture_run",
                &now,
                json!({"id": "blocked", "status": "changed"}),
            ),
            event(
                "ocr_result",
                &now,
                json!({"run_id": "allowed", "text": "visible"}),
            ),
            event(
                "ocr_result",
                &now,
                json!({"run_id": "blocked", "text": "private"}),
            ),
        ];
        let candidates = caption_candidates(&events, &cfg, NOW_MS, &Default::default(), |info| {
            llm_allowed(&focus, info)
        });
        let ids: Vec<_> = candidates.iter().map(|c| c.run_id.as_str()).collect();
        assert_eq!(ids, ["allowed"]);
        assert_eq!(candidates[0].ocr_text, "visible");
    }

    #[tokio::test]
    async fn retention_prunes_through_the_artifact_port() {
        let store: SharedStore = Arc::new(InMemoryStore::new());
        let deps = test_deps();
        let cfg = Config::default();

        // Nothing stored: a full sweep is a no-op with clean cutoffs.
        let (events, crops, frames, vectors) = prune_expired(&cfg, &deps, &store).await.unwrap();
        assert_eq!((events, crops, frames, vectors), (0, 0, 0, 0));
    }
}
