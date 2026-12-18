//! Canonical capture records and deletion tombstones.
//!
//! A `capture_manifest` event links one capture run to its original image
//! metadata, focused-window context, cropped diff artifacts and diff stats.
//! `ocr_result` and `embedding` events attach to the manifest by `run_id`.
//! `capture_deleted` tombstones mark selective deletions. Readers join the
//! events and honor tombstones before they expose capture content.

use crate::daemon::{
    diff::{DiffStats, Rect},
    focus::{FocusInfo, WindowContext},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

pub const MANIFEST_EVENT: &str = "capture_manifest";
pub const TOMBSTONE_EVENT: &str = "capture_deleted";
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OriginalImage {
    pub width: u32,
    pub height: u32,
    pub sha256: String,
    pub bytes: usize,
    pub stored: bool,
    pub path: Option<String>,
    pub retention_mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestCrop {
    pub region: Rect,
    pub path: String,
    pub sha256: String,
    pub bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureManifest {
    pub schema_version: u32,
    pub run_id: String,
    pub captured_at: String,
    pub trigger: String,
    pub focus: FocusInfo,
    pub window: WindowContext,
    pub original: OriginalImage,
    pub crops: Vec<ManifestCrop>,
    pub diff: DiffStats,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OcrLink {
    pub text: String,
    #[serde(default)]
    pub confidence: f32,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub crop_sha256: Option<String>,
    #[serde(default)]
    pub crop_path: Option<String>,
    #[serde(default)]
    pub region: Option<Rect>,
    #[serde(default)]
    pub cached: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingRef {
    pub id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub dimensions: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeletionTombstone {
    pub run_id: String,
    pub deleted_at: String,
    /// `original` removes only the original frame. `all` hides the record.
    pub scope: String,
    pub reason: String,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct CaptureRecord {
    pub manifest: CaptureManifest,
    pub ocr: Vec<OcrLink>,
    pub embeddings: Vec<EmbeddingRef>,
    /// True when a `scope = all` tombstone hides this record.
    pub deleted: bool,
    /// True when a tombstone removed the original image.
    pub original_deleted: bool,
    pub deletion: Option<DeletionTombstone>,
}

impl CaptureRecord {
    pub fn is_visible(&self) -> bool {
        !self.deleted
    }

    pub fn ocr_text(&self) -> String {
        self.ocr
            .iter()
            .map(|entry| entry.text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Build a deletion tombstone payload for `capture_deleted`.
pub fn tombstone_payload(run_id: &str, scope: &str, reason: &str, source: &str) -> Value {
    serde_json::json!({
        "run_id": run_id,
        "deleted_at": crate::daemon::config::now_iso(),
        "scope": scope,
        "reason": reason,
        "source": source,
    })
}

/// Join capture events into canonical records, newest metadata wins. Every
/// reader must call [`visible_records`] or check [`CaptureRecord::is_visible`]
/// before exposing content.
pub fn join_capture_records(events: &[Value]) -> Vec<CaptureRecord> {
    let mut records: Vec<CaptureRecord> = Vec::new();
    let mut by_run: HashMap<String, usize> = HashMap::new();

    for event in events {
        let kind = event
            .get("event_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let payload = event.get("payload").unwrap_or(&Value::Null);
        match kind {
            MANIFEST_EVENT => {
                let Ok(manifest) = serde_json::from_value::<CaptureManifest>(payload.clone())
                else {
                    continue;
                };
                if let Some(&index) = by_run.get(&manifest.run_id) {
                    // Keep the newest manifest for duplicate run ids, but
                    // never resurrect content a tombstone already removed.
                    let record = &mut records[index];
                    record.manifest = manifest;
                    if record.deleted {
                        record.manifest.crops.clear();
                        record.ocr.clear();
                        record.embeddings.clear();
                    }
                    if record.deleted || record.original_deleted {
                        record.manifest.original.stored = false;
                        record.manifest.original.path = None;
                    }
                    continue;
                }
                let index = records.len();
                by_run.insert(manifest.run_id.clone(), index);
                records.push(CaptureRecord {
                    manifest,
                    ocr: Vec::new(),
                    embeddings: Vec::new(),
                    deleted: false,
                    original_deleted: false,
                    deletion: None,
                });
            }
            "ocr_result" => {
                let Some(run_id) = payload.get("run_id").and_then(Value::as_str) else {
                    continue;
                };
                let Some(&index) = by_run.get(run_id) else {
                    continue;
                };
                let link = OcrLink {
                    text: payload
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    confidence: payload
                        .get("confidence")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0) as f32,
                    language: payload
                        .get("language")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    crop_sha256: payload
                        .get("crop_sha256")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    crop_path: payload
                        .get("crop_path")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    region: payload
                        .get("region")
                        .cloned()
                        .and_then(|value| serde_json::from_value(value).ok()),
                    cached: payload
                        .get("cached")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
                records[index].ocr.push(link);
            }
            "embedding" => {
                let Some(run_id) = payload.get("run_id").and_then(Value::as_str) else {
                    continue;
                };
                let Some(&index) = by_run.get(run_id) else {
                    continue;
                };
                let Some(id) = payload.get("id").and_then(Value::as_str) else {
                    continue;
                };
                records[index].embeddings.push(EmbeddingRef {
                    id: id.to_string(),
                    model: payload
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    dimensions: payload
                        .get("dimensions")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize,
                });
            }
            TOMBSTONE_EVENT => {
                let Ok(tombstone) = serde_json::from_value::<DeletionTombstone>(payload.clone())
                else {
                    continue;
                };
                let Some(&index) = by_run.get(&tombstone.run_id) else {
                    continue;
                };
                let record = &mut records[index];
                if tombstone.scope == "original" {
                    record.original_deleted = true;
                    record.manifest.original.stored = false;
                    record.manifest.original.path = None;
                } else if tombstone.scope == "all" {
                    record.deleted = true;
                    record.original_deleted = true;
                    record.manifest.original.stored = false;
                    record.manifest.original.path = None;
                    record.manifest.crops.clear();
                    record.ocr.clear();
                    record.embeddings.clear();
                }
                record.deletion = Some(tombstone);
            }
            _ => {}
        }
    }
    records
}

/// Canonical records that no `scope = all` tombstone hides.
pub fn visible_records(events: &[Value]) -> Vec<CaptureRecord> {
    join_capture_records(events)
        .into_iter()
        .filter(CaptureRecord::is_visible)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::diff::{DiffAlgorithm, Rect};
    use crate::daemon::focus::WindowContext;
    use serde_json::json;

    fn manifest(run_id: &str) -> CaptureManifest {
        CaptureManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            run_id: run_id.to_string(),
            captured_at: "2026-01-01T00:00:00Z".to_string(),
            trigger: "interval".to_string(),
            focus: FocusInfo {
                class: "kitty".to_string(),
                title: "shell".to_string(),
                ..Default::default()
            },
            window: WindowContext {
                process: Some("kitty".to_string()),
                ..Default::default()
            },
            original: OriginalImage {
                width: 100,
                height: 50,
                sha256: "frame-sha".to_string(),
                bytes: 1234,
                stored: true,
                path: Some("/tmp/frames/a.png".to_string()),
                retention_mode: "full_frame".to_string(),
            },
            crops: vec![ManifestCrop {
                region: Rect {
                    x: 1,
                    y: 2,
                    width: 3,
                    height: 4,
                },
                path: "/tmp/crops/a/000.png".to_string(),
                sha256: "crop-sha".to_string(),
                bytes: 55,
            }],
            diff: DiffStats {
                algorithm: DiffAlgorithm::AbsDiff,
                width: 100,
                height: 50,
                threshold: 12,
                changed_pixels: 12,
                changed_ratio: 0.01,
                components: 1,
                is_idle: false,
                regions: Vec::new(),
                computed_at: "2026-01-01T00:00:01Z".to_string(),
            },
        }
    }

    fn event(kind: &str, payload: Value) -> Value {
        json!({
            "seq": 1,
            "timestamp": "2026-01-01T00:00:00Z",
            "event_type": kind,
            "payload": payload,
        })
    }

    #[test]
    fn joins_manifest_with_ocr_and_embeddings() {
        let events = vec![
            event(
                MANIFEST_EVENT,
                serde_json::to_value(manifest("run-a")).unwrap(),
            ),
            event(
                "ocr_result",
                json!({
                    "run_id": "run-a",
                    "text": "hello",
                    "confidence": 0.9,
                    "language": "eng",
                    "crop_sha256": "crop-sha",
                    "region": { "x": 1, "y": 2, "width": 3, "height": 4 },
                }),
            ),
            event(
                "embedding",
                json!({
                    "run_id": "run-a",
                    "id": "run-a:0",
                    "model": "configured",
                    "dimensions": 3,
                }),
            ),
        ];
        let records = visible_records(&events);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.manifest.run_id, "run-a");
        assert_eq!(record.ocr.len(), 1);
        assert_eq!(record.ocr[0].text, "hello");
        assert_eq!(record.ocr[0].crop_sha256.as_deref(), Some("crop-sha"));
        assert_eq!(record.embeddings.len(), 1);
        assert_eq!(record.embeddings[0].id, "run-a:0");
        assert_eq!(record.ocr_text(), "hello");
    }

    #[test]
    fn original_tombstone_removes_only_the_frame() {
        let mut events = vec![
            event(
                MANIFEST_EVENT,
                serde_json::to_value(manifest("run-a")).unwrap(),
            ),
            event(
                "ocr_result",
                json!({ "run_id": "run-a", "text": "kept text" }),
            ),
            event(
                TOMBSTONE_EVENT,
                tombstone_payload("run-a", "original", "curation", "llm"),
            ),
        ];
        let records = join_capture_records(&events);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert!(record.is_visible());
        assert!(record.original_deleted);
        assert!(!record.manifest.original.stored);
        assert!(record.manifest.original.path.is_none());
        assert_eq!(record.ocr_text(), "kept text");
        assert_eq!(record.manifest.crops.len(), 1);

        // A later manifest event must not resurrect a tombstoned original.
        events.push(event(
            MANIFEST_EVENT,
            serde_json::to_value(manifest("run-a")).unwrap(),
        ));
        assert!(join_capture_records(&events)[0].original_deleted);
    }

    #[test]
    fn all_tombstone_hides_record_and_content() {
        let events = vec![
            event(
                MANIFEST_EVENT,
                serde_json::to_value(manifest("run-a")).unwrap(),
            ),
            event("ocr_result", json!({ "run_id": "run-a", "text": "hidden" })),
            event(
                TOMBSTONE_EVENT,
                tombstone_payload("run-a", "all", "user delete", "user"),
            ),
        ];
        let records = join_capture_records(&events);
        assert_eq!(records.len(), 1);
        assert!(!records[0].is_visible());
        assert!(records[0].ocr.is_empty());
        assert!(records[0].manifest.crops.is_empty());
        assert!(records[0].ocr_text().is_empty());
        assert!(visible_records(&events).is_empty());
    }

    #[test]
    fn malformed_manifest_is_ignored() {
        let events = vec![event(MANIFEST_EVENT, json!({ "run_id": "broken" }))];
        assert!(join_capture_records(&events).is_empty());
    }
}
