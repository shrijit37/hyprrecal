//! Scheduled LLM jobs: project inference, hourly and daily summaries, and
//! AI captions for recent capture runs.
//!
//! Jobs run on separate timers and are no-ops until their endpoints are
//! configured. Every run is logged to LevelDB with timings and status.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
use tokio::{sync::Mutex, task::JoinHandle};
use tracing::{info, warn};

use crate::{api::ApiAdapters, artifacts, config::Config, descriptions, store::SharedStore};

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

        // Summary and caption loops start unconditionally and re-check the
        // current config each tick, so enabling them from the Settings page
        // (followed by SIGUSR2 reload) takes effect without a daemon restart.
        for (kind, period) in [
            ("hourly", Duration::from_secs(3600)),
            ("daily", Duration::from_secs(86_400)),
        ] {
            let cancel = self.cancel.clone();
            let cfg = self.cfg.clone();
            let store = self.store.clone();
            self.handles.push(tokio::spawn(async move {
                loop {
                    let wait = {
                        let c = cfg.lock().await;
                        let enabled = match kind {
                            "hourly" => c.summaries.hourly_enabled,
                            _ => c.summaries.daily_enabled,
                        };
                        job_wait(enabled, period)
                    };
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {
                            // Re-read after sleeping so enabling the job from
                            // Settings during a short disabled wait takes
                            // effect on this wake instead of waiting a full
                            // period.
                            let c = cfg.lock().await.clone();
                            let enabled = match kind {
                                "hourly" => c.summaries.hourly_enabled,
                                _ => c.summaries.daily_enabled,
                            };
                            if !enabled || c.llm.endpoint.is_empty() { continue; }
                            if let Err(e) = run_summary(&c, &store, kind).await {
                                warn!(error = %e, kind, "summary job failed");
                            }
                        }
                        _ = cancel.notified() => break,
                    }
                }
            }));
        }

        let cancel = self.cancel.clone();
        let cfg = self.cfg.clone();
        let store = self.store.clone();
        self.handles.push(tokio::spawn(async move {
            loop {
                let wait = {
                    let c = cfg.lock().await;
                    let interval =
                        Duration::from_secs(c.capture_descriptions.interval_secs.max(60));
                    job_wait(c.capture_descriptions.enabled, interval)
                };
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {
                        // Re-read after the sleep; a Settings toggle during a
                        // disabled 60s wake must be honored immediately.
                        let c = cfg.lock().await.clone();
                        if !c.capture_descriptions.enabled || c.llm.endpoint.is_empty() {
                            continue;
                        }
                        if let Err(e) = run_capture_descriptions(&c, &store).await {
                            warn!(error = %e, "capture description job failed");
                        }
                    }
                    _ = cancel.notified() => break,
                }
            }
        }));

        // Retention cleanup runs regardless of whether LLM endpoints are set.
        let cancel = self.cancel.clone();
        let cfg = self.cfg.clone();
        let store = self.store.clone();
        self.handles.push(tokio::spawn(async move {
            loop {
                let c = cfg.lock().await.clone();
                match prune_expired(&c, &store).await {
                    Ok((events, dirs, files)) if events > 0 || dirs > 0 || files > 0 => {
                        info!(
                            events,
                            dirs,
                            files,
                            retention_days = c.privacy.retention_days,
                            "retention cleanup removed old data"
                        );
                        if let Err(e) = store
                            .append_now(
                                "retention_prune",
                                &json!({
                                    "events_deleted": events,
                                    "artifact_dirs_deleted": dirs,
                                    "artifact_files_deleted": files,
                                    "retention_days": c.privacy.retention_days,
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
                    _ = tokio::time::sleep(Duration::from_secs(3600)) => {}
                    _ = cancel.notified() => break,
                }
            }
        }));
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.cancel.notify_waiters();
        for handle in self.handles.drain(..) {
            handle.abort();
        }
        Ok(())
    }
}

/// Remove expired log events plus crop directories and full-frame files.
/// Returns `(events, artifact_dirs, artifact_files)`.
/// Longest sleep for a disabled job. Keeps config reloads responsive without
/// polling when the job is active.
fn job_wait(active: bool, period: Duration) -> Duration {
    if active {
        period
    } else {
        period.min(Duration::from_secs(60))
    }
}

pub async fn prune_expired(cfg: &Config, store: &SharedStore) -> Result<(usize, usize, usize)> {
    let days = i64::from(cfg.privacy.retention_days);
    let cutoff_ms = chrono::Utc::now().timestamp_millis() - days * 86_400_000;
    let events = store.prune_before(cutoff_ms).await?;
    let data_dir = Config::data_dir();
    let dirs = prune_artifact_dirs(&data_dir.join("crops"), cutoff_ms).await?;
    let files = prune_artifact_files(&data_dir.join("frames"), cutoff_ms).await?;
    Ok((events, dirs, files))
}

/// Epoch-ms modification time fallback for legacy artifacts without sidecar.
/// `None` when the filesystem cannot report it.
fn modified_ms(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

/// An artifact expires only when a readable timestamp (recorded capture time
/// or legacy mtime) is older than the cutoff. Unknown timestamps fail closed
/// and keep the artifact.
fn artifact_expired(sidecar_ms: Option<i64>, fallback_ms: Option<i64>, cutoff_ms: i64) -> bool {
    sidecar_ms.or(fallback_ms).is_some_and(|ms| ms < cutoff_ms)
}

/// Remove artifact directories whose capture timestamp is older than
/// `cutoff_ms`. Missing roots are fine.
async fn prune_artifact_dirs(root: &Path, cutoff_ms: i64) -> Result<usize> {
    let mut entries = match tokio::fs::read_dir(root).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    let mut removed = 0;
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        let meta = match tokio::fs::metadata(&path).await {
            Ok(meta) if meta.is_dir() => meta,
            _ => continue,
        };
        let fallback = modified_ms(&meta);
        let recorded = artifacts::read_timestamp(&artifacts::crop_timestamp_path(&path)).await;
        if artifact_expired(recorded, fallback, cutoff_ms) {
            tokio::fs::remove_dir_all(&path).await?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Remove flat full-frame files whose capture timestamp is older than
/// `cutoff_ms` (and their timestamp sidecars). Missing roots are fine.
async fn prune_artifact_files(root: &Path, cutoff_ms: i64) -> Result<usize> {
    let mut entries = match tokio::fs::read_dir(root).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    let mut removed = 0;
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if artifacts::is_timestamp_sidecar(&path) {
            continue;
        }
        let meta = match tokio::fs::metadata(&path).await {
            Ok(meta) if meta.is_file() => meta,
            _ => continue,
        };
        let fallback = modified_ms(&meta);
        let sidecar = artifacts::frame_timestamp_path(&path);
        let recorded = artifacts::read_timestamp(&sidecar).await;
        if artifact_expired(recorded, fallback, cutoff_ms) {
            tokio::fs::remove_file(&path).await?;
            match tokio::fs::remove_file(&sidecar).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            removed += 1;
        }
    }
    Ok(removed)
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

async fn run_project_inference(cfg: &Config, store: &SharedStore) -> Result<()> {
    let adapters = ApiAdapters::new(cfg.clone(), store.clone())?;
    let prompt = json!([{
        "role": "system",
        "content": "Infer the current project from recent screen context. Return JSON with name, confidence, reason."
    }]);
    let raw = adapters
        .llm(prompt.as_array().unwrap().clone(), Vec::new())
        .await?;
    let response = llm_json(&raw);
    let confidence = response
        .pointer("/confidence")
        .or_else(|| raw.pointer("/confidence"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let accepted = confidence >= cfg.project_tracking.threshold;
    store
        .append_now(
            "project_inference",
            &json!({
                "timestamp": crate::config::now_iso(),
                "response": response,
                "model": cfg.llm.model,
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
                "content": llm_text(&response),
                "model": cfg.llm.model,
            }),
        )
        .await?;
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
/// `capture_descriptions.json` store (user and AI edits).
fn caption_candidates(
    events: &[Value],
    cfg: &Config,
    existing_descriptions: &std::collections::HashSet<String>,
) -> Vec<CaptionCandidate> {
    let cutoff = chrono::Utc::now().timestamp_millis()
        - i64::from(cfg.capture_descriptions.lookback_hours) * 3_600_000;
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

/// Persist one AI caption into the shared JSON store the Timeline edits. A
/// caption that already exists (especially a user edit) is never overwritten,
/// and the check happens under the shared cross-process lock.
fn save_capture_description_at(path: &Path, run_id: &str, description: &str) -> Result<bool> {
    descriptions::update_at::<serde_json::Map<String, Value>, _>(path, |data| {
        if data.contains_key(run_id) {
            return Ok(false);
        }
        data.insert(
            run_id.to_string(),
            json!({
                "runId": run_id,
                "description": description,
                "source": "ai",
                "updatedAt": crate::config::now_iso(),
            }),
        );
        Ok(true)
    })
}

async fn run_capture_descriptions(cfg: &Config, store: &SharedStore) -> Result<()> {
    let events = store.recent_events(crate::store::TAIL_CAP).await;
    let path = descriptions::path();
    let existing: std::collections::HashSet<String> =
        descriptions::load_at::<std::collections::HashMap<String, Value>>(&path)
            .into_keys()
            .collect();
    let candidates = caption_candidates(&events, cfg, &existing);
    if candidates.is_empty() {
        return Ok(());
    }
    let adapters = ApiAdapters::new(cfg.clone(), store.clone())?;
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
    let messages = json!([
        {
            "role": "system",
            "content": "You caption short screen-capture sessions for a personal activity log. \
    For each item, write one short sentence (max 20 words) saying what the person was doing, \
    from the OCR text alone. Do not invent details. Reply with a JSON array of \
    {\"run_id\": string, \"description\": string} and nothing else."
        },
        { "role": "user", "content": serde_json::to_string(&items)? }
    ]);
    let response = adapters
        .llm(messages.as_array().unwrap().clone(), Vec::new())
        .await?;
    let captions = parse_captions(&response);
    let known: std::collections::HashSet<&str> =
        candidates.iter().map(|c| c.run_id.as_str()).collect();
    let mut written = 0;
    for (run_id, description) in captions {
        if !known.contains(run_id.as_str()) {
            continue;
        }
        if !save_capture_description_at(&path, &run_id, &description)? {
            continue;
        }
        store
            .append_now(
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

    fn event(kind: &str, at: &str, payload: Value) -> Value {
        json!({ "event_type": kind, "timestamp": at, "payload": payload })
    }

    #[test]
    fn candidates_are_recent_changed_runs_with_text_and_no_caption() {
        let cfg = Config::default();
        let now = chrono::Utc::now().to_rfc3339();
        let old = (chrono::Utc::now() - chrono::Duration::hours(48)).to_rfc3339();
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
        let candidates = caption_candidates(&events, &cfg, &Default::default());
        let ids: Vec<_> = candidates.iter().map(|c| c.run_id.as_str()).collect();
        assert_eq!(ids, ["a"]);
        assert_eq!(candidates[0].ocr_text, "hello world");
    }

    #[test]
    fn candidates_are_capped_by_batch_size() {
        let mut cfg = Config::default();
        cfg.capture_descriptions.batch_size = 1;
        let now = chrono::Utc::now().to_rfc3339();
        let events = vec![
            event("capture_run", &now, json!({"id": "a", "status": "changed"})),
            event("capture_run", &now, json!({"id": "b", "status": "changed"})),
            event("ocr_result", &now, json!({"run_id": "a", "text": "one"})),
            event("ocr_result", &now, json!({"run_id": "b", "text": "two"})),
        ];
        // Newest first: b comes before a.
        let candidates = caption_candidates(&events, &cfg, &Default::default());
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
        let now = chrono::Utc::now().to_rfc3339();
        let events = vec![
            event("capture_run", &now, json!({"id": "a", "status": "changed"})),
            event("ocr_result", &now, json!({"run_id": "a", "text": "hello"})),
        ];
        let existing = ["a".to_string()].into_iter().collect();
        assert!(caption_candidates(&events, &cfg, &existing).is_empty());
    }

    #[test]
    fn ai_captions_use_the_shared_json_store_and_keep_user_edits() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(descriptions::CAPTURE_DESCRIPTIONS_FILE);
        std::fs::write(
            &path,
            r#"{"a":{"runId":"a","description":"mine","source":"user","updatedAt":"now"}}"#,
        )
        .unwrap();
        assert!(!save_capture_description_at(&path, "a", "model text").unwrap());
        assert!(save_capture_description_at(&path, "b", "model text").unwrap());
        let data = descriptions::load_at::<serde_json::Map<String, Value>>(&path);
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

    #[tokio::test]
    async fn artifact_dirs_are_pruned_only_when_older_than_cutoff() {
        let root =
            std::env::temp_dir().join(format!("hyprrecal-prune-test-{}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&root).await;
        tokio::fs::create_dir_all(root.join("run-old"))
            .await
            .unwrap();
        tokio::fs::write(root.join("run-old").join("000.png"), b"x")
            .await
            .unwrap();
        tokio::fs::write(root.join("not-a-dir"), b"y")
            .await
            .unwrap();

        // Future cutoff removes expired run dirs but leaves plain files.
        let removed = prune_artifact_dirs(&root, i64::MAX / 2).await.unwrap();
        assert_eq!(removed, 1);
        assert!(!root.join("run-old").exists());
        assert!(root.join("not-a-dir").exists());

        // A cutoff in the past keeps everything still present.
        let removed = prune_artifact_dirs(&root, 0).await.unwrap();
        assert_eq!(removed, 0);
        assert!(root.join("not-a-dir").exists());

        // Missing root is a no-op.
        assert_eq!(
            prune_artifact_dirs(&root.join("missing"), 0).await.unwrap(),
            0
        );

        // Full frames are flat files: expired ones are removed, dirs skipped.
        let frames = root.join("frames");
        tokio::fs::create_dir_all(frames.join("nested"))
            .await
            .unwrap();
        tokio::fs::write(frames.join("old.png"), b"z")
            .await
            .unwrap();
        let removed = prune_artifact_files(&frames, i64::MAX / 2).await.unwrap();
        assert_eq!(removed, 1);
        assert!(!frames.join("old.png").exists());
        assert!(frames.join("nested").exists());
        assert_eq!(prune_artifact_files(&frames, 0).await.unwrap(), 0);
        assert_eq!(
            prune_artifact_files(&root.join("missing"), 0)
                .await
                .unwrap(),
            0
        );
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn retention_uses_artifact_timestamps_not_fresh_mtimes() {
        let root = std::env::temp_dir().join(format!("hyprrecal-prune-ts-{}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&root).await;
        let crops = root.join("crops");
        let frames = root.join("frames");
        tokio::fs::create_dir_all(crops.join("run-old"))
            .await
            .unwrap();
        tokio::fs::create_dir_all(crops.join("run-new"))
            .await
            .unwrap();
        tokio::fs::create_dir_all(&frames).await.unwrap();
        // Files have fresh mtimes (just written), but their sidecars carry
        // the capture run time used for retention.
        tokio::fs::write(crops.join("run-old").join("000.png"), b"old")
            .await
            .unwrap();
        artifacts::write_timestamp(&artifacts::crop_timestamp_path(&crops.join("run-old")), 500)
            .await
            .unwrap();
        tokio::fs::write(crops.join("run-new").join("000.png"), b"old")
            .await
            .unwrap();
        artifacts::write_timestamp(
            &artifacts::crop_timestamp_path(&crops.join("run-new")),
            2_000,
        )
        .await
        .unwrap();
        let old_frame = frames.join("run-old.png");
        let new_frame = frames.join("run-new.png");
        tokio::fs::write(&old_frame, b"old").await.unwrap();
        artifacts::write_timestamp(&artifacts::frame_timestamp_path(&old_frame), 500)
            .await
            .unwrap();
        tokio::fs::write(&new_frame, b"old").await.unwrap();
        artifacts::write_timestamp(&artifacts::frame_timestamp_path(&new_frame), 2_000)
            .await
            .unwrap();

        let cutoff = 1_000;
        assert_eq!(prune_artifact_dirs(&crops, cutoff).await.unwrap(), 1);
        assert!(!crops.join("run-old").exists());
        assert!(crops.join("run-new").join("000.png").exists());
        assert_eq!(prune_artifact_files(&frames, cutoff).await.unwrap(), 1);
        assert!(!old_frame.exists());
        assert!(!artifacts::frame_timestamp_path(&old_frame).exists());
        assert!(new_frame.exists());
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[test]
    fn artifact_without_readable_timestamp_is_kept() {
        // Both the recorded capture timestamp and the fallback mtime are
        // unknown: fail closed and retain the artifact.
        assert!(!artifact_expired(None, None, i64::MAX));
        // A recorded capture time takes precedence over the fallback mtime.
        assert!(artifact_expired(Some(5), Some(100), 10));
        assert!(!artifact_expired(Some(15), Some(5), 10));
        // Legacy artifacts without a sidecar fall back to mtime.
        assert!(artifact_expired(None, Some(5), 10));
        assert!(!artifact_expired(None, Some(15), 10));
    }
}
