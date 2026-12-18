//! Capture artifacts for the GUI: crop file paths and user descriptions.
//!
//! Crops stay on disk and are shown by path (the image element loads the
//! file), so the GUI never holds base64 copies of screenshots in memory.
//! Descriptions are a small JSON store in the daemon's data directory.

use anyhow::{Context, Result};
use hyprrecal_daemon::config::Config;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, path::PathBuf};

const DESC_FILE: &str = "capture_descriptions.json";
/// The most crop images listed for one run, so a huge run stays bounded.
const TAIL_CAP: usize = 9;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CropImage {
    pub index: usize,
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DescriptionSource {
    User,
    Ai,
    Ocr,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDescription {
    pub run_id: String,
    pub description: String,
    pub source: DescriptionSource,
    pub updated_at: String,
}

fn descriptions_path() -> PathBuf {
    Config::data_dir().join(DESC_FILE)
}

pub fn load_descriptions() -> HashMap<String, CaptureDescription> {
    let path = descriptions_path();
    fs::read_to_string(&path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default()
}

pub fn save_description(
    run_id: String,
    description: String,
    source: DescriptionSource,
) -> Result<CaptureDescription> {
    let mut data = load_descriptions();
    let desc = CaptureDescription {
        run_id: run_id.clone(),
        description,
        source,
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    data.insert(run_id, desc.clone());
    let path = descriptions_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, serde_json::to_string_pretty(&data)?)?;
    fs::rename(tmp, &path)?;
    Ok(desc)
}

/// Crop PNGs of one run, sorted by name, bounded by [`TAIL_CAP`].
pub fn load_crops(run_id: &str) -> Result<Vec<CropImage>> {
    let dir = Config::data_dir().join("crops").join(run_id);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "png"))
        .collect();
    entries.sort();
    let mut out = Vec::new();
    for (index, path) in entries.into_iter().take(TAIL_CAP).enumerate() {
        let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let (width, height) = png_dims(&bytes).unwrap_or((0, 0));
        out.push(CropImage {
            index,
            path: path.display().to_string(),
            width,
            height,
            bytes: bytes.len(),
        });
    }
    Ok(out)
}

/// PNG signature + IHDR chunk give the dimensions without decoding pixels.
fn png_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((width, height))
}
