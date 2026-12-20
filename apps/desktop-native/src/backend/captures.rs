//! Capture artifacts for the GUI: frame and crop file paths and user descriptions.
//!
//! Images stay on disk and are shown by path (the image element loads the
//! file), so the GUI never holds base64 copies of screenshots in memory.
//! Descriptions are a small JSON store in the daemon's data directory.

use crate::adapters::descriptions;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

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
#[serde(rename_all = "camelCase")]
pub struct FrameImage {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

/// All retained media for one capture run: the optional original full frame
/// and the bounded list of changed-region crops.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunMedia {
    pub run_id: String,
    pub frame: Option<FrameImage>,
    pub crops: Vec<CropImage>,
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

pub fn load_descriptions() -> HashMap<String, CaptureDescription> {
    descriptions::load_at(&descriptions::path_in(&data_dir()))
}

pub fn save_description(
    run_id: String,
    description: String,
    source: DescriptionSource,
) -> Result<CaptureDescription> {
    let desc = CaptureDescription {
        run_id: run_id.clone(),
        description,
        source,
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    descriptions::update_at::<HashMap<String, CaptureDescription>, _>(
        &descriptions::path_in(&data_dir()),
        |data| {
            data.insert(run_id, desc.clone());
            Ok(())
        },
    )?;
    Ok(desc)
}

/// Resolved data directory for GUI-side artifact paths. Environment reads stay
/// in the adapter, once per call site.
fn data_dir() -> PathBuf {
    crate::adapters::runtime::paths_from_env().data_dir
}

/// Whether a run id is safe to use as a path segment or frame file name.
pub fn valid_run_id(run_id: &str) -> bool {
    !run_id.is_empty()
        && run_id.len() <= 128
        && run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Load the retained full frame and crops for one run. The loader reads only
/// PNG headers and file lengths, never the image bytes.
pub fn load_run_media(run_id: &str) -> Result<RunMedia> {
    if !valid_run_id(run_id) {
        bail!("unsafe capture run id");
    }
    let root = data_dir();
    let frame = load_frame(&root.join("frames").join(format!("{run_id}.png")))?;
    let crops = load_crops(&root.join("crops").join(run_id))?;
    Ok(RunMedia {
        run_id: run_id.to_string(),
        frame,
        crops,
    })
}

fn load_frame(path: &Path) -> Result<Option<FrameImage>> {
    let Ok(meta) = fs::metadata(path) else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Ok(None);
    }
    let (width, height) = read_png_dims(path)?.unwrap_or((0, 0));
    Ok(Some(FrameImage {
        path: path.display().to_string(),
        width,
        height,
        bytes: meta.len() as usize,
    }))
}

fn load_crops(dir: &Path) -> Result<Vec<CropImage>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "png"))
        .collect();
    entries.sort();
    // Keep the most recent crops (the tail of the sorted file names), not
    // the first ones, while the daemon may retain up to 16 regions.
    let start = entries.len().saturating_sub(TAIL_CAP);
    let mut out = Vec::new();
    for (position, path) in entries.into_iter().enumerate().skip(start) {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let (width, height) = read_png_dims(&path)?.unwrap_or((0, 0));
        // The index is the crop's own number from its file stem, so a capped
        // list still names the real region instead of the output position.
        let index = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.parse::<usize>().ok())
            .unwrap_or(position);
        out.push(CropImage {
            index,
            path: path.display().to_string(),
            width,
            height,
            bytes: meta.len() as usize,
        });
    }
    Ok(out)
}

/// Read only the PNG signature and IHDR chunk: dimensions without decoding
/// or buffering the image.
fn read_png_dims(path: &Path) -> Result<Option<(u32, u32)>> {
    let mut file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut header = [0_u8; 24];
    if file.read_exact(&mut header).is_err() {
        return Ok(None);
    }
    Ok(png_dims(&header))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_ids_cannot_escape_the_artifact_directories() {
        assert!(valid_run_id("run-1"));
        assert!(valid_run_id("550e8400-e29b-41d4-a716-446655440000"));
        for bad in ["", "..", "a/b", "a\\b", ".hidden", "run 1", "run\u{0}"] {
            assert!(!valid_run_id(bad), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn png_header_yields_dimensions_and_rejects_other_bytes() {
        let png = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x05,
        ];
        assert_eq!(png_dims(&png), Some((10, 5)));
        assert_eq!(png_dims(b"not a png"), None);
    }

    #[test]
    fn crop_list_keeps_the_most_recent_files_with_their_real_indices() {
        let dir = std::env::temp_dir().join(format!("hyprrecal-crops-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let png = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x05,
        ];
        for index in 0..12 {
            fs::write(dir.join(format!("{index:03}.png")), png).unwrap();
        }
        let crops = load_crops(&dir).unwrap();
        assert_eq!(crops.len(), TAIL_CAP);
        assert_eq!(crops.first().map(|crop| crop.index), Some(3));
        assert_eq!(crops.last().map(|crop| crop.index), Some(11));
        assert!(crops[0].path.ends_with("003.png"));
        let _ = fs::remove_dir_all(&dir);
    }
}
