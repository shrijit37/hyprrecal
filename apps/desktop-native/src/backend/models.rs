//! Local-model status and control for the Settings page.
//!
//! Status comes from the daemon IPC snapshot (`models` array); control
//! actions (download, cancel, delete) go through `POST /models`. When the
//! daemon is not reachable the GUI falls back to measuring the models
//! directory on disk so cards still show installed state.

use anyhow::{Context, Result};

pub use crate::daemon::models::{DEFAULT_EMBEDDING_MODEL, DEFAULT_OCR_MODEL};

/// Built-in embedding dimensions for a local model id, or 0 when unknown.
pub fn model_dimensions(id: &str) -> usize {
    crate::daemon::models::entry(id)
        .map(|entry| entry.dimensions)
        .unwrap_or(0)
}
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_millis(1_500);
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;

/// UI-facing model status, matching the daemon's `ModelStatus` JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiModelStatus {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub license: String,
    pub languages: String,
    pub dimensions: usize,
    /// Estimated download size (catalog bytes).
    pub disk_bytes: u64,
    /// Measured size of the installed directory (0 when absent).
    pub disk_used: u64,
    /// `not_installed` | `downloading` | `installed` | `failed`
    pub state: String,
    /// 0-100 while downloading.
    pub progress: f32,
    pub error: Option<String>,
    /// Estimated peak RAM in bytes.
    pub ram_bytes: u64,
    /// Recommended CPU threads.
    pub cpu_threads: usize,
    /// GPU note from the catalog.
    pub gpu_note: String,
    /// Quality note rendered as the "intelligence" column.
    pub intelligence: String,
}

/// Fallback when the daemon is down: measure the models dir on disk and join
/// it with the static catalog so cards still render.
pub fn statuses_offline() -> Vec<UiModelStatus> {
    let paths = crate::adapters::runtime::paths_from_env();
    let models_dir = paths.data_dir.join("models");
    crate::daemon::models::MODELS
        .iter()
        .map(|entry| {
            let dir = models_dir.join(entry.id);
            // One readiness rule everywhere: the store knows the runtime
            // installs an extracted dylib instead of the downloaded tarball.
            let complete = crate::adapters::model_store::is_installed(&paths.data_dir, entry);
            UiModelStatus {
                id: entry.id.to_string(),
                kind: kind_label(entry.kind).to_string(),
                name: entry.name.to_string(),
                license: entry.license.to_string(),
                languages: entry.languages.to_string(),
                dimensions: entry.dimensions,
                disk_bytes: entry.disk_bytes,
                disk_used: crate::adapters::model_store::dir_size(&dir),
                state: if complete {
                    "installed".to_string()
                } else {
                    "not_installed".to_string()
                },
                progress: 0.0,
                error: None,
                ram_bytes: entry.resources.ram_bytes,
                cpu_threads: entry.resources.cpu_threads,
                gpu_note: entry.resources.gpu_note.to_string(),
                intelligence: entry.resources.intelligence.to_string(),
            }
        })
        .collect()
}

fn kind_label(kind: crate::daemon::models::ModelKind) -> &'static str {
    match kind {
        crate::daemon::models::ModelKind::Embeddings => "embeddings",
        crate::daemon::models::ModelKind::Ocr => "ocr",
        crate::daemon::models::ModelKind::Runtime => "runtime",
    }
}

/// Config-loading variant used by the Settings page: reads config.json, then
/// posts the action over the resolved IPC socket.
pub fn send_model_action_cfg(model_id: &str, action: &str) -> Result<()> {
    if !matches!(action, "download" | "cancel" | "delete") {
        anyhow::bail!("unknown model action '{action}'");
    }
    let paths = crate::adapters::runtime::paths_from_env();
    let metadata = crate::adapters::metadata::FileModelMetadata::new(paths.data_dir.clone());
    let config = crate::adapters::config_store::load(&paths.config_path, &metadata)
        .context("loading config for model action")?;
    let socket = crate::adapters::ipc_server::socket_path(&config, &paths.data_dir);
    post_model_action(&socket, action, model_id)
}

fn post_model_action(socket: &Path, action: &str, model_id: &str) -> Result<()> {
    let body = json!({ "action": action, "model": model_id }).to_string();
    let request = format!(
        "POST /models HTTP/1.1\r\nHost: hyprrecal\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("connecting to daemon IPC at {}", socket.display()))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.write_all(request.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.take(MAX_RESPONSE_BYTES).read_to_end(&mut raw)?;
    let (head, body) = split_response(&raw)?;
    let head = String::from_utf8_lossy(head);
    if !head.starts_with("HTTP/1.1 2") {
        let message = String::from_utf8_lossy(body);
        anyhow::bail!("model action failed: {}", message.trim());
    }
    Ok(())
}

fn split_response(raw: &[u8]) -> Result<(&[u8], &[u8])> {
    let marker = b"\r\n\r\n";
    let at = raw
        .windows(marker.len())
        .position(|window| window == marker)
        .context("malformed daemon IPC response")?;
    Ok((&raw[..at], &raw[at + marker.len()..]))
}

/// Parse the `models` array out of a raw snapshot JSON value.
#[cfg(test)]
pub(crate) fn statuses_from_snapshot(snapshot: &serde_json::Value) -> Vec<UiModelStatus> {
    snapshot
        .get("models")
        .and_then(serde_json::Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(|entry| serde_json::from_value(entry.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_model_status_from_snapshot_json() {
        let raw = serde_json::json!({
            "models": [
                {
                    "id": "bge-small-en-v1.5",
                    "kind": "embeddings",
                    "name": "BGE small English v1.5",
                    "license": "MIT",
                    "languages": "English",
                    "dimensions": 384,
                    "diskBytes": 133806060,
                    "diskUsed": 0,
                    "state": "not_installed",
                    "progress": 0.0,
                    "error": null,
                    "ramBytes": 367001600,
                    "cpuThreads": 2,
                    "gpuNote": "None (CPU)",
                    "intelligence": "Best small (MTEB ~62)"
                }
            ]
        });
        let models = statuses_from_snapshot(&raw);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "bge-small-en-v1.5");
        assert_eq!(models[0].state, "not_installed");
        assert_eq!(models[0].dimensions, 384);
    }

    /// The wire contract: what the daemon actually serializes must parse
    /// into `UiModelStatus`. Guards against drift between the two shapes.
    #[test]
    fn daemon_model_status_json_deserializes_into_ui_status() {
        let entry = crate::daemon::models::entry("bge-small-en-v1.5").expect("catalog entry");
        let status = crate::daemon::model_manager::ModelStatus {
            id: entry.id.to_string(),
            kind: entry.kind,
            name: entry.name.to_string(),
            license: entry.license.to_string(),
            languages: entry.languages.to_string(),
            dimensions: entry.dimensions,
            disk_bytes: entry.disk_bytes,
            disk_used: 1234,
            state: crate::daemon::model_manager::DownloadState::Downloading,
            progress: 42.5,
            error: None,
            resources: entry.resources,
        };
        let snapshot = serde_json::json!({ "models": [status] });
        let models = statuses_from_snapshot(&snapshot);
        assert_eq!(models.len(), 1, "daemon JSON failed to parse: {snapshot}");
        let model = &models[0];
        assert_eq!(model.id, "bge-small-en-v1.5");
        assert_eq!(model.kind, "embeddings");
        assert_eq!(model.state, "downloading");
        assert_eq!(model.disk_bytes, entry.disk_bytes);
        assert_eq!(model.disk_used, 1234);
        assert_eq!(model.progress, 42.5);
        assert_eq!(model.ram_bytes, entry.resources.ram_bytes);
        assert_eq!(model.cpu_threads, entry.resources.cpu_threads);
        assert_eq!(model.gpu_note, entry.resources.gpu_note);
        assert_eq!(model.intelligence, entry.resources.intelligence);
    }
}
