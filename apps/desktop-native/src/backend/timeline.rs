//! Timeline selection helpers shared by the backend resources and UI.
//!
//! Capture runs come from the bounded event tail. Selection is explicit once
//! the user picks a block or a run, and otherwise follows the newest run or
//! the most recent activity block.

use crate::daemon::records;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub use crate::daemon::activity::{ActivityBlock, ActivityStatus, ActivityWindow};
pub use crate::daemon::diff::Rect;

/// Run ids whose OCR or capture context matches a Timeline text query.
pub fn matching_capture_run_ids(events: &[Value], query: &str) -> HashSet<String> {
    crate::daemon::insight::matching_capture_run_ids(events, query)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureRun {
    pub run_id: String,
    pub time_ms: i64,
    pub status: String,
}

/// One extracted text block recorded for a capture run.
#[derive(Clone, Debug, PartialEq)]
pub struct RunOcr {
    pub text: String,
    pub confidence: f32,
    pub language: String,
    pub region: Option<Rect>,
    pub crop_path: Option<String>,
    pub crop_sha256: Option<String>,
}

/// One retained changed-region crop from the capture manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunCrop {
    pub region: Rect,
    pub path: String,
    pub sha256: String,
    pub bytes: usize,
}

/// Joined capture metadata for the Timeline screenshot details.
/// Values come from the `capture_run` event, the canonical
/// `capture_manifest` record, and its joined `ocr_result` events.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunDetails {
    pub run_id: String,
    pub time_ms: Option<i64>,
    pub captured_at: Option<String>,
    pub status: String,
    pub trigger: Option<String>,
    pub app_class: Option<String>,
    pub window_title: Option<String>,
    pub workspace: Option<String>,
    pub process: Option<String>,
    pub browser_tab: Option<String>,
    pub terminal_cwd: Option<String>,
    pub retention_mode: Option<String>,
    pub original_width: Option<u32>,
    pub original_height: Option<u32>,
    pub original_bytes: Option<usize>,
    pub original_stored: Option<bool>,
    pub crop_count: Option<usize>,
    pub changed_pixels: Option<u64>,
    pub changed_ratio: Option<f32>,
    pub regions: Option<usize>,
    pub diff_regions: Vec<Rect>,
    pub crops: Vec<RunCrop>,
    pub ocr: Vec<RunOcr>,
}

/// What the Timeline currently focuses on. `time_ms` identifies the selected
/// activity block; `run_id` is the run shown in the stage and described in
/// the activity section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineAnchor {
    pub run_id: Option<String>,
    pub time_ms: Option<i64>,
}

pub fn parse_ms(raw: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.timestamp_millis())
}

fn event_payload(event: &Value) -> &Value {
    event.get("payload").unwrap_or(&Value::Null)
}

fn capture_start_ms(payload: &Value) -> Option<i64> {
    payload
        .get("started_at")
        .or_else(|| payload.get("startedAt"))
        .or_else(|| payload.get("capture_started_at"))
        .and_then(Value::as_str)
        .and_then(parse_ms)
}

/// The time of a capture run: its capture start when recorded, otherwise the
/// log envelope timestamp.
pub fn event_time_ms(event: &Value) -> Option<i64> {
    capture_start_ms(event_payload(event)).or_else(|| {
        event
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ms)
    })
}

/// Joined details for one capture run, or `None` when neither a capture run
/// nor a visible manifest exists in the event tail.
pub fn run_details(events: &[Value], run_id: &str) -> Option<RunDetails> {
    let run_event = events.iter().rev().find(|event| {
        let kind = event
            .get("event_type")
            .or_else(|| event.get("eventType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if kind != "capture_run" {
            return false;
        }
        let payload = event_payload(event);
        payload
            .get("run_id")
            .or_else(|| payload.get("id"))
            .and_then(Value::as_str)
            == Some(run_id)
    });
    let record = records::join_capture_records(events)
        .into_iter()
        .find(|record| record.is_visible() && record.manifest.run_id == run_id);
    if run_event.is_none() && record.is_none() {
        return None;
    }

    let mut details = RunDetails {
        run_id: run_id.to_string(),
        status: "unknown".into(),
        ..RunDetails::default()
    };
    if let Some(event) = run_event {
        details.time_ms = event_time_ms(event);
        let payload = event_payload(event);
        if let Some(status) = payload.get("status").and_then(Value::as_str) {
            details.status = status.to_string();
        }
        if let Some(diff) = payload.get("diff").filter(|value| value.is_object()) {
            details.changed_pixels = diff.get("changed_pixels").and_then(Value::as_u64);
            details.changed_ratio = diff
                .get("changed_ratio")
                .and_then(Value::as_f64)
                .map(|ratio| ratio as f32);
            details.regions = diff
                .get("regions")
                .and_then(Value::as_array)
                .map(Vec::len)
                .or_else(|| {
                    diff.get("components")
                        .and_then(Value::as_u64)
                        .map(|count| count as usize)
                });
        }
    }
    if let Some(record) = record {
        let manifest = record.manifest;
        details.captured_at = non_empty(manifest.captured_at);
        details.trigger = non_empty(manifest.trigger);
        details.app_class = non_empty(manifest.focus.class);
        details.window_title = non_empty(manifest.focus.title);
        details.workspace = non_empty(manifest.focus.workspace_name).or_else(|| {
            (manifest.focus.workspace_id != 0).then(|| manifest.focus.workspace_id.to_string())
        });
        details.process = manifest.window.process.and_then(non_empty);
        details.browser_tab = manifest.window.browser_tab.and_then(non_empty);
        details.terminal_cwd = manifest.window.terminal_cwd.and_then(non_empty);
        details.retention_mode = non_empty(manifest.original.retention_mode);
        details.original_width = Some(manifest.original.width);
        details.original_height = Some(manifest.original.height);
        details.original_bytes = Some(manifest.original.bytes);
        details.original_stored = Some(manifest.original.stored);
        details.crop_count = Some(manifest.crops.len());
        details.changed_pixels = Some(manifest.diff.changed_pixels as u64);
        details.changed_ratio = Some(manifest.diff.changed_ratio);
        details.regions = Some(manifest.diff.regions.len());
        details.diff_regions = manifest.diff.regions;
        details.crops = manifest
            .crops
            .into_iter()
            .map(|crop| RunCrop {
                region: crop.region,
                path: crop.path,
                sha256: crop.sha256,
                bytes: crop.bytes,
            })
            .collect();
        details.ocr = record
            .ocr
            .into_iter()
            .filter_map(|entry| {
                let text = entry.text.trim();
                (!text.is_empty()).then(|| RunOcr {
                    text: text.to_string(),
                    confidence: entry.confidence,
                    language: entry.language.trim().to_string(),
                    region: entry.region,
                    crop_path: entry.crop_path.map(|path| path.trim().to_string()),
                    crop_sha256: entry.crop_sha256.map(|sha| sha.trim().to_string()),
                })
            })
            .collect();
    }
    Some(details)
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Unique capture runs in the tail, newest first. Each run uses its latest
/// record so repeated observations keep one timeline entry.
pub fn capture_runs(events: &[Value]) -> Vec<CaptureRun> {
    let mut by_id: HashMap<String, CaptureRun> = HashMap::new();
    for event in events {
        let kind = event
            .get("event_type")
            .or_else(|| event.get("eventType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if kind != "capture_run" {
            continue;
        }
        let payload = event_payload(event);
        let Some(run_id) = payload
            .get("run_id")
            .or_else(|| payload.get("id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let time_ms = event_time_ms(event).unwrap_or(0);
        let status = payload
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        by_id.insert(
            run_id.to_string(),
            CaptureRun {
                run_id: run_id.to_string(),
                time_ms,
                status,
            },
        );
    }
    let mut runs: Vec<CaptureRun> = by_id.into_values().collect();
    runs.sort_by(|a, b| {
        b.time_ms
            .cmp(&a.time_ms)
            .then_with(|| a.run_id.cmp(&b.run_id))
    });
    runs
}

/// One row in the Timeline capture history list. Built from the bounded
/// event tail so filtering and paging never widen the stage's media load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureListRow {
    pub run_id: String,
    pub time_ms: i64,
    /// Normalized filter status: captured, idle, skipped or pending.
    pub status: &'static str,
    pub raw_status: String,
    pub app_class: String,
    pub window_title: String,
    pub project: String,
    pub regions: usize,
    pub ocr_excerpt: String,
}

fn project_name_from_event(payload: &Value) -> String {
    payload
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| {
            payload
                .get("project")
                .and_then(|project| project.get("name").and_then(Value::as_str))
        })
        .or_else(|| payload.get("project").and_then(Value::as_str))
        .or_else(|| payload.get("project_id").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string()
}

fn diff_region_count(payload: &Value) -> usize {
    let Some(diff) = payload.get("diff") else {
        return 0;
    };
    match diff.get("regions") {
        Some(Value::Array(regions)) => regions.len(),
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0) as usize,
        _ => diff.get("components").and_then(Value::as_u64).unwrap_or(0) as usize,
    }
}

/// Project capture runs for the Timeline history list. Joins manifests and
/// OCR once, maps project inference evidence runs to names, and normalizes
/// the capture status used by the status filter.
pub fn capture_list(events: &[Value]) -> Vec<CaptureListRow> {
    use std::collections::HashSet;

    let joined = records::join_capture_records(events);
    let mut records_by_run: HashMap<String, records::CaptureRecord> = HashMap::new();
    for record in joined {
        records_by_run.insert(record.manifest.run_id.clone(), record);
    }

    let mut completed: HashSet<String> = HashSet::new();
    let mut payloads_by_run: HashMap<String, Value> = HashMap::new();
    let mut projects_by_run: HashMap<String, String> = HashMap::new();
    for event in events {
        let kind = event
            .get("event_type")
            .or_else(|| event.get("eventType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let payload = event_payload(event);
        match kind {
            "capture_processed" => {
                let run_id = payload
                    .get("run_id")
                    .or_else(|| payload.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !run_id.is_empty()
                    && matches!(
                        payload.get("outcome").and_then(Value::as_str),
                        Some("processed" | "complete")
                    )
                {
                    completed.insert(run_id.to_string());
                }
            }
            "capture_run" => {
                if let Some(run_id) = payload
                    .get("run_id")
                    .or_else(|| payload.get("id"))
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    payloads_by_run.insert(run_id.to_string(), payload.clone());
                    let project = project_name_from_event(payload);
                    if !project.is_empty() {
                        projects_by_run.insert(run_id.to_string(), project);
                    }
                }
            }
            "project_inference" => {
                let project = project_name_from_event(payload);
                if project.is_empty() {
                    continue;
                }
                if let Some(runs) = payload.get("evidence_run_ids").and_then(Value::as_array) {
                    for run_id in runs.iter().filter_map(Value::as_str) {
                        projects_by_run.insert(run_id.to_string(), project.clone());
                    }
                }
            }
            _ => {}
        }
    }

    capture_runs(events)
        .into_iter()
        .map(|run| {
            let payload = payloads_by_run
                .get(&run.run_id)
                .cloned()
                .unwrap_or(Value::Null);
            let raw_status = payload
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or(run.status.as_str())
                .to_string();
            let is_idle = payload
                .get("is_idle")
                .or_else(|| payload.get("isIdle"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let status = if raw_status == "skipped" {
                "skipped"
            } else if raw_status == "idle" || is_idle {
                "idle"
            } else if completed.contains(&run.run_id)
                || matches!(raw_status.as_str(), "captured" | "processed" | "complete")
            {
                "captured"
            } else if raw_status == "changed" {
                "pending"
            } else {
                "captured"
            };

            let record = records_by_run.get(&run.run_id);
            let visible = record.is_some_and(records::CaptureRecord::is_visible);
            let app_class = record
                .filter(|_| visible)
                .map(|record| record.manifest.focus.class.clone())
                .unwrap_or_default();
            let window_title = record
                .filter(|_| visible)
                .map(|record| record.manifest.focus.title.clone())
                .unwrap_or_default();
            let manifest_regions = record
                .filter(|_| visible)
                .map(|record| {
                    let ocr_regions = record
                        .ocr
                        .iter()
                        .filter(|entry| entry.region.is_some())
                        .count();
                    record
                        .manifest
                        .diff
                        .regions
                        .len()
                        .max(record.manifest.crops.len())
                        .max(ocr_regions)
                })
                .unwrap_or(0);
            let regions = manifest_regions.max(diff_region_count(&payload));
            let mut ocr_excerpt = record
                .filter(|_| visible)
                .map(records::CaptureRecord::ocr_text)
                .unwrap_or_default();
            if ocr_excerpt.chars().count() > 180 {
                ocr_excerpt = ocr_excerpt.chars().take(180).collect::<String>() + "…";
            }
            let project = projects_by_run
                .get(&run.run_id)
                .cloned()
                .unwrap_or_else(|| project_name_from_event(&payload));

            CaptureListRow {
                run_id: run.run_id,
                time_ms: run.time_ms,
                status,
                raw_status,
                app_class,
                window_title,
                project,
                regions,
                ocr_excerpt,
            }
        })
        .collect()
}

/// Whether `time_ms` falls inside `block`. Interior boundaries are
/// half-open, so adjacent blocks never both match. The final window edge
/// belongs to the block that ends there: a selection at exactly
/// `window_end_ms` still resolves to the last block.
pub fn time_in_block(block: &ActivityBlock, window_end_ms: i64, time_ms: i64) -> bool {
    (time_ms >= block.start_ms && time_ms < block.end_ms)
        || (time_ms == window_end_ms && block.end_ms == window_end_ms)
}

/// The block containing `time_ms`; a time at the final window edge selects
/// the last block.
pub fn block_for_time(window: &ActivityWindow, time_ms: i64) -> Option<&ActivityBlock> {
    window
        .blocks
        .iter()
        .find(|block| time_in_block(block, window.window_end_ms, time_ms))
}

pub fn latest_run_in_block<'a>(
    runs: &'a [CaptureRun],
    block: &ActivityBlock,
    window_end_ms: i64,
) -> Option<&'a CaptureRun> {
    runs.iter()
        .find(|run| time_in_block(block, window_end_ms, run.time_ms))
}

/// Runs inside a block, oldest first, for bounded previous/next navigation.
pub fn runs_in_block(
    runs: &[CaptureRun],
    block: &ActivityBlock,
    window_end_ms: i64,
) -> Vec<CaptureRun> {
    let mut out: Vec<CaptureRun> = runs
        .iter()
        .filter(|run| time_in_block(block, window_end_ms, run.time_ms))
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.time_ms
            .cmp(&b.time_ms)
            .then_with(|| a.run_id.cmp(&b.run_id))
    });
    out
}

/// Resolve the explicit selection, or follow the newest run / last block.
pub fn anchor(
    events: &[Value],
    selected_run_id: Option<&str>,
    selected_time_ms: Option<i64>,
    window: Option<&ActivityWindow>,
) -> TimelineAnchor {
    let runs = capture_runs(events);
    if let Some(run_id) = selected_run_id {
        let time_ms = runs
            .iter()
            .find(|run| run.run_id == run_id)
            .map(|run| run.time_ms)
            .or(selected_time_ms);
        return TimelineAnchor {
            run_id: Some(run_id.to_string()),
            time_ms,
        };
    }
    if let Some(time_ms) = selected_time_ms {
        let run_id = window
            .and_then(|window| {
                block_for_time(window, time_ms)
                    .and_then(|block| latest_run_in_block(&runs, block, window.window_end_ms))
            })
            .map(|run| run.run_id.clone());
        return TimelineAnchor {
            run_id,
            time_ms: Some(time_ms),
        };
    }
    if let Some(latest) = runs.first() {
        return TimelineAnchor {
            run_id: Some(latest.run_id.clone()),
            time_ms: Some(latest.time_ms),
        };
    }
    let last_block = window
        .and_then(|window| window.blocks.last())
        .map(|block| block.start_ms);
    TimelineAnchor {
        run_id: None,
        time_ms: last_block,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::activity::from_events;
    use serde_json::json;

    fn iso(ms: i64) -> String {
        chrono::DateTime::from_timestamp_millis(ms)
            .unwrap()
            .to_rfc3339()
    }

    fn capture(ms: i64, id: &str) -> Value {
        json!({
            "event_type": "capture_run",
            "timestamp": iso(ms),
            "payload": {"id": id, "status": "changed", "started_at": iso(ms)},
        })
    }

    #[test]
    fn anchor_follows_latest_run_then_selected_block_and_run() {
        let now = 1_700_000_000_000_i64;
        let old = now - 3_600_000;
        let recent = now - 60_000;
        let events = vec![
            json!({"event_type": "daemon_start", "timestamp": iso(old), "payload": {"pid": 1}}),
            capture(old, "old"),
            capture(recent, "recent"),
        ];
        let window = from_events(&events, now, true);

        let auto = anchor(&events, None, None, Some(&window));
        assert_eq!(auto.run_id.as_deref(), Some("recent"));
        assert_eq!(auto.time_ms, Some(recent));

        let block_time = window
            .blocks
            .iter()
            .find(|b| old >= b.start_ms && old < b.end_ms)
            .map(|b| b.start_ms)
            .unwrap();
        let block = anchor(&events, None, Some(block_time), Some(&window));
        assert_eq!(block.run_id.as_deref(), Some("old"));

        let explicit = anchor(&events, Some("old"), Some(block_time), Some(&window));
        assert_eq!(explicit.run_id.as_deref(), Some("old"));
        assert_eq!(explicit.time_ms, Some(old));

        let empty_block = window
            .blocks
            .iter()
            .find(|b| b.status == crate::daemon::activity::ActivityStatus::Inactive)
            .map(|b| b.start_ms)
            .unwrap();
        let none = anchor(&events, None, Some(empty_block), Some(&window));
        assert_eq!(none.run_id, None);
        assert_eq!(none.time_ms, Some(empty_block));
    }

    #[test]
    fn run_details_join_manifest_layout_and_ocr() {
        use crate::daemon::diff::{DiffAlgorithm, DiffStats, Rect};
        use crate::daemon::focus::{FocusInfo, WindowContext};
        use crate::daemon::records::{
            CaptureManifest, MANIFEST_EVENT, MANIFEST_SCHEMA_VERSION, ManifestCrop, OriginalImage,
        };

        let manifest = CaptureManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            run_id: "run-a".into(),
            captured_at: "2026-01-01T12:00:00Z".into(),
            trigger: "interval".into(),
            focus: FocusInfo {
                class: "dev.hyprrecal".into(),
                title: "HyprRecal".into(),
                workspace_id: 1,
                workspace_name: "1".into(),
                ..Default::default()
            },
            window: WindowContext {
                process: Some("nsh-app-hyprrec".into()),
                browser_tab: Some("https://nsh.dev".into()),
                terminal_child: None,
                terminal_cwd: None,
            },
            original: OriginalImage {
                width: 1920,
                height: 1080,
                sha256: "frame-sha".into(),
                bytes: 2048,
                stored: true,
                path: Some("/tmp/frames/run-a.png".into()),
                retention_mode: "full_frame".into(),
            },
            crops: vec![ManifestCrop {
                region: Rect {
                    x: 10,
                    y: 20,
                    width: 30,
                    height: 40,
                },
                path: "/tmp/crops/run-a/000.png".into(),
                sha256: "crop-sha".into(),
                bytes: 100,
            }],
            diff: DiffStats {
                algorithm: DiffAlgorithm::AbsDiff,
                width: 1920,
                height: 1080,
                threshold: 20,
                changed_pixels: 42,
                changed_ratio: 0.01,
                components: 1,
                is_idle: false,
                regions: vec![Rect {
                    x: 10,
                    y: 20,
                    width: 30,
                    height: 40,
                }],
                computed_at: "2026-01-01T12:00:01Z".into(),
            },
        };
        let events = vec![
            json!({
                "event_type": "capture_run",
                "timestamp": iso(0),
                "payload": {
                    "run_id": "run-a",
                    "status": "changed",
                    "started_at": iso(0),
                    "diff": {
                        "changed_pixels": 42,
                        "changed_ratio": 0.01,
                        "regions": [],
                    },
                },
            }),
            json!({
                "event_type": MANIFEST_EVENT,
                "timestamp": iso(0),
                "payload": manifest,
            }),
            json!({
                "event_type": "ocr_result",
                "timestamp": iso(1000),
                "payload": {
                    "run_id": "run-a",
                    "text": "Ship the timeline details.",
                    "confidence": 0.92,
                    "language": "eng",
                },
            }),
        ];
        let details = run_details(&events, "run-a").expect("run details");
        assert_eq!(details.status, "changed");
        assert_eq!(details.captured_at.as_deref(), Some("2026-01-01T12:00:00Z"));
        assert_eq!(details.app_class.as_deref(), Some("dev.hyprrecal"));
        assert_eq!(details.window_title.as_deref(), Some("HyprRecal"));
        assert_eq!(details.workspace.as_deref(), Some("1"));
        assert_eq!(details.process.as_deref(), Some("nsh-app-hyprrec"));
        assert_eq!(details.browser_tab.as_deref(), Some("https://nsh.dev"));
        assert_eq!(details.retention_mode.as_deref(), Some("full_frame"));
        assert_eq!(details.original_width, Some(1920));
        assert_eq!(details.original_height, Some(1080));
        assert_eq!(details.original_stored, Some(true));
        assert_eq!(details.crop_count, Some(1));
        assert_eq!(details.changed_pixels, Some(42));
        assert_eq!(details.regions, Some(1));
        assert_eq!(details.ocr.len(), 1);
        assert_eq!(details.ocr[0].text, "Ship the timeline details.");
        assert_eq!(details.ocr[0].language, "eng");

        // An `all` tombstone hides the record and its OCR text.
        let deleted = vec![
            events[0].clone(),
            events[1].clone(),
            events[2].clone(),
            json!({
                "event_type": "capture_deleted",
                "timestamp": iso(2000),
                "payload": {
                    "run_id": "run-a",
                    "deleted_at": iso(2000),
                    "scope": "all",
                    "reason": "user delete",
                    "source": "user",
                },
            }),
        ];
        let hidden = run_details(&deleted, "run-a").expect("run status remains");
        assert_eq!(hidden.status, "changed");
        assert!(hidden.ocr.is_empty());
        assert_eq!(hidden.window_title, None);
        assert!(run_details(&deleted, "missing").is_none());
    }

    #[test]
    fn runs_in_block_are_bounded_and_chronological() {
        let now = 1_700_000_000_000_i64;
        let a = now - 120_000;
        let b = now - 60_000;
        let events = vec![capture(a, "a"), capture(b, "b")];
        let window = from_events(&events, now, true);
        let runs = capture_runs(&events);
        assert_eq!(
            runs.iter().map(|r| r.run_id.as_str()).collect::<Vec<_>>(),
            vec!["b", "a"]
        );
        let block = block_for_time(&window, a).unwrap();
        let in_block = runs_in_block(&runs, block, window.window_end_ms);
        assert_eq!(
            in_block
                .iter()
                .map(|r| r.run_id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }

    #[test]
    fn the_window_end_belongs_to_the_last_block() {
        use crate::daemon::activity::{ActivityStatus, ActivityTotals};

        fn block(start_ms: i64, end_ms: i64) -> ActivityBlock {
            ActivityBlock {
                status: ActivityStatus::Processed,
                start_ms,
                end_ms,
                active: true,
                skipped: 0,
                pending: 0,
                processed: 0,
                captures: 0,
            }
        }
        let window = ActivityWindow {
            generated_at_ms: 3_000,
            window_start_ms: 0,
            window_end_ms: 3_000,
            blocks: vec![block(0, 1_000), block(1_000, 3_000)],
            totals: ActivityTotals::default(),
        };
        let runs = vec![
            CaptureRun {
                run_id: "edge".into(),
                time_ms: 3_000,
                status: "changed".into(),
            },
            CaptureRun {
                run_id: "b".into(),
                time_ms: 2_000,
                status: "changed".into(),
            },
            CaptureRun {
                run_id: "a".into(),
                time_ms: 500,
                status: "changed".into(),
            },
        ];

        let last = block_for_time(&window, window.window_end_ms).unwrap();
        assert_eq!(last, &window.blocks[1]);
        assert_eq!(
            runs_in_block(&runs, last, window.window_end_ms)
                .iter()
                .map(|run| run.run_id.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "edge"]
        );
        assert_eq!(
            latest_run_in_block(&runs, last, window.window_end_ms).map(|run| run.run_id.as_str()),
            Some("edge")
        );

        // An interior boundary belongs to the next block only.
        assert_eq!(block_for_time(&window, 1_000).unwrap(), &window.blocks[1]);
        assert_eq!(block_for_time(&window, 999).unwrap(), &window.blocks[0]);
        assert_eq!(
            runs_in_block(&runs, &window.blocks[0], window.window_end_ms)
                .iter()
                .map(|run| run.run_id.as_str())
                .collect::<Vec<_>>(),
            vec!["a"]
        );
    }
}
