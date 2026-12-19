//! Summary-driven curation decisions and safe original-image deletion.
//!
//! In `curated` retention mode a summary job may ask the model which stored
//! originals to keep or delete. Decisions are untrusted input: only known
//! run ids can be acted on, only files inside `frames/` named `<run_id>.png`
//! are removed, and every applied or skipped decision is logged as a
//! `capture_curation` event. Unknown or failed decisions never delete data.

use anyhow::Result;
use serde_json::{Value, json};
use std::path::Path;

use crate::daemon::{
    config::Config,
    ports::{ArtifactStore, Clock, SharedStore},
    records,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurationAction {
    Keep,
    Delete,
    Skip,
}

impl CurationAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Delete => "delete",
            Self::Skip => "skip",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunDecision {
    pub run_id: String,
    pub action: CurationAction,
    pub reason: String,
}

/// Parse `runs` / `decisions` / `images` decisions from a summary JSON reply.
/// Duplicate run ids keep the last decision; unknown actions become `Skip`.
pub fn parse_decisions(root: &Value) -> Vec<RunDecision> {
    let Some(items) = root
        .get("runs")
        .or_else(|| root.get("decisions"))
        .or_else(|| root.get("images"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out: Vec<RunDecision> = Vec::new();
    for item in items {
        let Some(run_id) = item
            .get("run_id")
            .or_else(|| item.get("runId"))
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let raw = item
            .get("decision")
            .or_else(|| item.get("action"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let action = match raw.as_str() {
            "delete" | "remove" | "discard" => CurationAction::Delete,
            "keep" | "retain" | "save" => CurationAction::Keep,
            _ if item.get("keep").and_then(Value::as_bool) == Some(true) => CurationAction::Keep,
            _ if item.get("keep").and_then(Value::as_bool) == Some(false) => CurationAction::Delete,
            _ => CurationAction::Skip,
        };
        let reason = item
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .chars()
            .take(240)
            .collect::<String>();
        if let Some(existing) = out.iter_mut().find(|d| d.run_id == run_id) {
            existing.action = action;
            existing.reason = reason;
        } else {
            out.push(RunDecision {
                run_id: run_id.to_string(),
                action,
                reason,
            });
        }
        if out.len() >= 1_000 {
            break;
        }
    }
    out
}

/// One curation decision request for a known run. Grouping the fields keeps
/// the call boundary explicit and avoids positional argument mistakes.
pub struct CurationRequest<'a> {
    pub run_id: &'a str,
    pub action: CurationAction,
    pub reason: &'a str,
    pub path: Option<&'a Path>,
    pub model: &'a str,
}

/// Apply one untrusted curation decision for a known run. Records
/// `capture_curation` for every decision, whether applied or skipped, and
/// returns the outcome string.
pub async fn apply_decision(
    cfg: &Config,
    clock: &dyn Clock,
    artifacts: &dyn ArtifactStore,
    store: &SharedStore,
    request: CurationRequest<'_>,
) -> Result<String> {
    let CurationRequest {
        run_id,
        action,
        reason,
        path,
        model,
    } = request;
    let mut applied = false;
    let mut outcome = action.as_str().to_string();
    if action == CurationAction::Skip {
        outcome = "skipped_unknown_action".to_string();
    } else if action == CurationAction::Delete {
        if cfg.privacy.retention_mode != "curated" {
            outcome = "skipped_not_curated".to_string();
        } else if !cfg.summaries.curation_enabled {
            outcome = "skipped_curation_disabled".to_string();
        } else if let Some(path) = path {
            match artifacts.remove_original(run_id, Path::new(path)).await {
                Ok(removed) => {
                    applied = true;
                    outcome = if removed {
                        "deleted".to_string()
                    } else {
                        "deleted_missing_file".to_string()
                    };
                    let tombstone = records::tombstone_payload_with(
                        clock,
                        run_id,
                        "original",
                        if reason.is_empty() {
                            "llm curation"
                        } else {
                            reason
                        },
                        "llm",
                    );
                    store
                        .append_now_json(records::TOMBSTONE_EVENT, &tombstone)
                        .await?;
                }
                Err(e) => {
                    outcome = format!("skipped_unsafe_path: {e}");
                }
            }
        } else {
            outcome = "skipped_no_stored_original".to_string();
        }
    } else if action == CurationAction::Keep {
        applied = true;
        outcome = "kept".to_string();
    }
    let recorded_outcome = outcome.clone();
    store
        .append_now_json(
            "capture_curation",
            &json!({
                "run_id": run_id,
                "decision": action.as_str(),
                "outcome": outcome,
                "applied": applied,
                "reason": reason,
                "model": model,
            }),
        )
        .await?;
    Ok(recorded_outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::store::Store;
    use crate::daemon::config::Config;
    use std::sync::Arc;

    #[test]
    fn parses_keep_delete_and_unknown_decisions() {
        let root = json!({
            "runs": [
                {"run_id": "a", "decision": "DELETE", "reason": "duplicate"},
                {"runId": "b", "keep": true, "reason": "important"},
                {"id": "c", "decision": "maybe"},
                {"run_id": "d", "keep": false},
                {"run_id": "a", "decision": "keep"},
                {"decision": "delete"}
            ]
        });
        let decisions = parse_decisions(&root);
        assert_eq!(decisions.len(), 4);
        assert_eq!(decisions[0].action, CurationAction::Keep);
        assert_eq!(decisions[1].action, CurationAction::Keep);
        assert_eq!(decisions[2].action, CurationAction::Skip);
        assert_eq!(decisions[3].action, CurationAction::Delete);
        assert!(parse_decisions(&json!({"summary": "plain text"})).is_empty());
        assert!(parse_decisions(&json!(null)).is_empty());
    }

    #[tokio::test]
    async fn curation_only_deletes_in_curated_mode_and_logs_decisions() {
        let dir = tempfile::TempDir::new().unwrap();
        let store: SharedStore = Arc::new(Store::open(&dir.path().join("leveldb")).unwrap());
        let mut cfg = Config::default();
        cfg.privacy.retention_mode = "curated".to_string();
        let artifacts = crate::adapters::artifacts::FsArtifacts::new(dir.path().to_path_buf());
        let frames = artifacts.frames_dir();
        tokio::fs::create_dir_all(&frames).await.unwrap();
        let path = frames.join("run-a.png");
        tokio::fs::write(&path, b"png").await.unwrap();
        let clock = crate::adapters::runtime::FixedClock(1_000);

        apply_decision(
            &cfg,
            &clock,
            &artifacts,
            &store,
            CurationRequest {
                run_id: "run-a",
                action: CurationAction::Delete,
                reason: "duplicate",
                path: Some(&path),
                model: "test-model",
            },
        )
        .await
        .unwrap();
        assert!(!path.exists());
        let events = store.recent_events(10).await;
        assert_eq!(events.len(), 2); // tombstone then curation, oldest first
        assert_eq!(events[0]["payload"]["scope"], "original");
        assert_eq!(events[1]["payload"]["outcome"], "deleted");

        // In another mode the decision is recorded but the file is kept.
        cfg.privacy.retention_mode = "full_frame".to_string();
        let kept = frames.join("run-b.png");
        tokio::fs::write(&kept, b"png").await.unwrap();
        apply_decision(
            &cfg,
            &clock,
            &artifacts,
            &store,
            CurationRequest {
                run_id: "run-b",
                action: CurationAction::Delete,
                reason: "duplicate",
                path: Some(&kept),
                model: "test-model",
            },
        )
        .await
        .unwrap();
        assert!(kept.exists());
        let events = store.recent_events(10).await;
        assert_eq!(
            events.last().unwrap()["payload"]["outcome"],
            "skipped_not_curated"
        );
    }
}
