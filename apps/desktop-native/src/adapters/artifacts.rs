//! Filesystem adapter for capture artifacts: crops, full frames, timestamp
//! sidecars, retention deletes, and local vector-record pruning.
//!
//! The daemon core calls this through the `ArtifactStore` port. Every write
//! records a `.captured_at` sidecar with the capture run's epoch milliseconds
//! so retention expires artifacts by capture time, not file copy time.

use anyhow::{Context, Result};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::daemon::artifacts::{
    crop_timestamp_path, frame_timestamp_path, is_timestamp_sidecar, parse_timestamp,
};
use crate::daemon::ports::ArtifactStore;

/// Filesystem-backed artifact store rooted at the daemon data directory.
pub struct FsArtifacts {
    data_dir: PathBuf,
}

impl FsArtifacts {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }
}

/// Create `dir` and make it owner-only. Capture artifacts are private data,
/// so the process umask must not expose them.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Best-effort owner-only permission on an existing file.
async fn restrict_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .await
            .with_context(|| format!("restricting {}", path.display()))?;
    }
    let _ = path;
    Ok(())
}

/// Write a capture artifact and restrict it to the owner.
async fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    tokio::fs::write(path, bytes)
        .await
        .with_context(|| format!("writing {}", path.display()))?;
    restrict_file(path).await
}

/// Write the capture-run timestamp sidecar for an artifact.
pub async fn write_timestamp(path: &Path, timestamp_ms: i64) -> Result<()> {
    tokio::fs::write(path, timestamp_ms.to_string())
        .await
        .with_context(|| format!("writing capture timestamp {}", path.display()))
}

/// Read and strictly parse an artifact timestamp sidecar.
pub async fn read_timestamp(path: &Path) -> Option<i64> {
    let raw = tokio::fs::read_to_string(path).await.ok()?;
    parse_timestamp(&raw)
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
fn expired(sidecar_ms: Option<i64>, fallback_ms: Option<i64>, cutoff_ms: i64) -> bool {
    sidecar_ms.or(fallback_ms).is_some_and(|ms| ms < cutoff_ms)
}

/// Whether a run id is safe to use as a path segment or frame file name.
pub fn valid_run_id(run_id: &str) -> bool {
    !run_id.is_empty()
        && run_id.len() <= 128
        && run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[async_trait]
impl ArtifactStore for FsArtifacts {
    fn crops_dir(&self, run_id: &str) -> PathBuf {
        self.data_dir.join("crops").join(run_id)
    }

    fn frames_dir(&self) -> PathBuf {
        self.data_dir.join("frames")
    }

    fn frame_path(&self, run_id: &str) -> PathBuf {
        self.frames_dir().join(format!("{run_id}.png"))
    }

    async fn write_crop(
        &self,
        run_id: &str,
        index: usize,
        png: &[u8],
        captured_at_ms: i64,
    ) -> Result<PathBuf> {
        if !valid_run_id(run_id) {
            anyhow::bail!("unsafe capture run id");
        }
        let dir = self.crops_dir(run_id);
        ensure_private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let stamp = crop_timestamp_path(&dir);
        write_timestamp(&stamp, captured_at_ms).await?;
        restrict_file(&stamp).await?;
        let path = dir.join(format!("{index:03}.png"));
        write_private(&path, png).await?;
        Ok(path)
    }

    async fn write_frame(&self, run_id: &str, png: &[u8], captured_at_ms: i64) -> Result<String> {
        if !valid_run_id(run_id) {
            anyhow::bail!("unsafe capture run id");
        }
        let dir = self.frames_dir();
        ensure_private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(format!("{run_id}.png"));
        write_private(&path, png).await?;
        let stamp = frame_timestamp_path(&path);
        write_timestamp(&stamp, captured_at_ms).await?;
        restrict_file(&stamp).await?;
        Ok(path.display().to_string())
    }

    async fn read_crop(&self, path: &Path) -> Result<Vec<u8>> {
        tokio::fs::read(path)
            .await
            .with_context(|| format!("reading {}", path.display()))
    }

    async fn prune_crops(&self, cutoff_ms: i64) -> Result<usize> {
        let mut entries = match tokio::fs::read_dir(self.data_dir.join("crops")).await {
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
            let recorded = read_timestamp(&crop_timestamp_path(&path)).await;
            if expired(recorded, fallback, cutoff_ms) {
                tokio::fs::remove_dir_all(&path).await?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    async fn prune_frames(&self, cutoff_ms: i64) -> Result<usize> {
        let mut entries = match tokio::fs::read_dir(self.frames_dir()).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let mut removed = 0;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if is_timestamp_sidecar(&path) {
                continue;
            }
            let meta = match tokio::fs::metadata(&path).await {
                Ok(meta) if meta.is_file() => meta,
                _ => continue,
            };
            let fallback = modified_ms(&meta);
            let sidecar = frame_timestamp_path(&path);
            let recorded = read_timestamp(&sidecar).await;
            if expired(recorded, fallback, cutoff_ms) {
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

    /// Remove the stored original PNG for `run_id` only if `path` is a regular
    /// file directly inside `frames/` with the expected name. Returns whether
    /// a file was removed; a missing file returns `false`.
    async fn remove_original(&self, run_id: &str, path: &Path) -> Result<bool> {
        if !valid_run_id(run_id) {
            anyhow::bail!("unsafe run id for original deletion");
        }
        let expected_name = format!("{run_id}.png");
        if path.file_name().and_then(|n| n.to_str()) != Some(expected_name.as_str()) {
            anyhow::bail!("original path does not match run id");
        }
        let frames_dir = self.frames_dir();
        let Ok(root) = std::fs::canonicalize(&frames_dir) else {
            return Ok(false);
        };
        let Some(parent) = path.parent() else {
            anyhow::bail!("original path has no parent");
        };
        let Ok(parent) = std::fs::canonicalize(parent) else {
            return Ok(false);
        };
        if parent != root {
            anyhow::bail!("original path is outside the frames directory");
        }
        let canonical = parent.join(&expected_name);
        let meta = match tokio::fs::symlink_metadata(&canonical).await {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        if !meta.file_type().is_file() {
            anyhow::bail!("original path is not a regular file");
        }
        tokio::fs::remove_file(&canonical).await?;
        let sidecar = frame_timestamp_path(&canonical);
        match tokio::fs::remove_file(&sidecar).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(true)
    }

    async fn prune_vectors(&self, collection: &str, cutoff_ms: i64) -> Result<usize> {
        let path = self.data_dir.join("vectors").join(format!(
            "{}.jsonl",
            super::vector::collection_file_name(collection)
        ));
        super::vector::prune_local(&path, cutoff_ms).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn crops_and_frames_write_with_sidecars_and_prune_by_timestamp() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = FsArtifacts::new(dir.path().to_path_buf());
        let crop = store.write_crop("run-old", 0, b"old", 500).await.unwrap();
        assert_eq!(crop, store.crops_dir("run-old").join("000.png"));
        let frame = store.write_frame("run-old", b"old", 500).await.unwrap();
        assert_eq!(frame, store.frame_path("run-old").display().to_string());

        assert_eq!(store.prune_crops(1_000).await.unwrap(), 1);
        assert_eq!(store.prune_frames(1_000).await.unwrap(), 1);
        assert!(!store.crops_dir("run-old").exists());
        assert!(!store.frame_path("run-old").exists());

        // Fresh artifacts survive a past cutoff; unsafe ids are refused.
        store.write_crop("run-new", 0, b"new", 2_000).await.unwrap();
        store.write_frame("run-new", b"new", 2_000).await.unwrap();
        assert_eq!(store.prune_crops(1_000).await.unwrap(), 0);
        assert_eq!(store.prune_frames(1_000).await.unwrap(), 0);
        assert!(store.write_crop("../escape", 0, b"x", 1).await.is_err());
        assert!(store.write_frame("bad id", b"x", 1).await.is_err());
    }

    #[tokio::test]
    async fn original_deletion_is_limited_to_the_frames_directory() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = FsArtifacts::new(dir.path().to_path_buf());
        let frames = store.frames_dir();
        tokio::fs::create_dir_all(&frames).await.unwrap();
        let file = frames.join("run-1.png");
        tokio::fs::write(&file, b"png").await.unwrap();
        assert!(store.remove_original("run-1", &file).await.unwrap());
        assert!(!file.exists());
        assert!(!store.remove_original("run-1", &file).await.unwrap());

        // Path traversal, wrong file names and symlinks are rejected/ignored.
        let outside = dir.path().join("other.png");
        tokio::fs::write(&outside, b"png").await.unwrap();
        assert!(store.remove_original("run-2", &outside).await.is_err());
        let wrong_name = frames.join("other.png");
        tokio::fs::write(&wrong_name, b"png").await.unwrap();
        assert!(store.remove_original("run-2", &wrong_name).await.is_err());
        #[cfg(unix)]
        {
            let link = frames.join("run-3.png");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(store.remove_original("run-3", &link).await.is_err());
            assert!(outside.exists());
        }
    }
}
