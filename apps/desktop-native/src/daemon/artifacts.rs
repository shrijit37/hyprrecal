//! Timestamp metadata stored alongside capture artifacts.
//!
//! Retention must expire crops and full frames by the capture run time, not
//! by filesystem `mtime` (which changes when files are copied or restored).
//! Each artifact directory/file therefore has a small sidecar recording the
//! run's epoch milliseconds, compared against the same cutoff as the event
//! log. Missing sidecars fall back to `mtime` for legacy artifacts only.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Sidecar inside a `crops/<run_id>/` directory.
pub const CROP_TIMESTAMP_FILE: &str = ".captured_at";
/// Suffix appended to a full-frame path (`<run_id>.png.captured_at`).
pub const FRAME_TIMESTAMP_SUFFIX: &str = ".captured_at";
const MAX_TIMESTAMP_DIGITS: usize = 20;

pub fn crop_timestamp_path(crop_dir: &Path) -> PathBuf {
    crop_dir.join(CROP_TIMESTAMP_FILE)
}

pub fn frame_timestamp_path(frame_path: &Path) -> PathBuf {
    let mut path = frame_path.as_os_str().to_os_string();
    path.push(FRAME_TIMESTAMP_SUFFIX);
    PathBuf::from(path)
}

/// Whether this entry is retention metadata rather than an artifact itself.
pub fn is_timestamp_sidecar(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == CROP_TIMESTAMP_FILE || name.ends_with(FRAME_TIMESTAMP_SUFFIX))
}

/// Parse a non-negative decimal epoch-milliseconds timestamp.
pub fn parse_timestamp(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_TIMESTAMP_DIGITS
        || !trimmed.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    trimmed.parse::<i64>().ok()
}

pub async fn write_timestamp(path: &Path, timestamp_ms: i64) -> Result<()> {
    tokio::fs::write(path, timestamp_ms.to_string())
        .await
        .with_context(|| format!("writing capture timestamp {}", path.display()))
}

pub async fn read_timestamp(path: &Path) -> Option<i64> {
    let raw = tokio::fs::read_to_string(path).await.ok()?;
    parse_timestamp(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_parse_strictly_and_sidecar_paths_are_derived() {
        assert_eq!(parse_timestamp(" 1766000000000\n"), Some(1_766_000_000_000));
        for invalid in ["", "-1", "12x", "1.5", "1766000000000000000000"] {
            assert_eq!(parse_timestamp(invalid), None, "{invalid}");
        }
        let frame = Path::new("/data/frames/run-1.png");
        assert_eq!(
            frame_timestamp_path(frame),
            PathBuf::from("/data/frames/run-1.png.captured_at")
        );
        assert!(is_timestamp_sidecar(&frame_timestamp_path(frame)));
        assert!(is_timestamp_sidecar(&crop_timestamp_path(Path::new(
            "/data/crops/run-1"
        ))));
        assert!(!is_timestamp_sidecar(frame));
    }
}
