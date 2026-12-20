//! Shared atomic store for `capture_descriptions.json`, behind the
//! `DescriptionStore` port.
//!
//! The GUI edits captions and the daemon's caption job writes AI captions to
//! the same file, possibly from different processes. Every mutation takes an
//! advisory file lock and replaces the file with an atomic rename, so a
//! read-modify-write cannot silently drop a concurrent edit.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use crate::daemon::ports::{Clock, DescriptionStore};

pub const CAPTURE_DESCRIPTIONS_FILE: &str = "capture_descriptions.json";

/// Path of the shared descriptions file under `data_dir`.
pub fn path_in(data_dir: &Path) -> PathBuf {
    data_dir.join(CAPTURE_DESCRIPTIONS_FILE)
}

/// Tolerant read at an explicit path; missing or unreadable/invalid files are
/// empty.
pub fn load_at<T: DeserializeOwned + Default>(path: &Path) -> T {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Atomically read-modify-write an explicit store path. The callback runs
/// while the cross-process lock is held, and nothing is written if it fails.
pub fn update_at<T, R>(path: &Path, update: impl FnOnce(&mut T) -> Result<R>) -> Result<R>
where
    T: Serialize + DeserializeOwned + Default,
{
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let _guard = lock_at(path)?;
    let mut data = match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<T>(&raw)
            .with_context(|| format!("invalid descriptions file {}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => T::default(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let result = update(&mut data)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let serialized = serde_json::to_vec_pretty(&data)?;
    let write = (|| -> Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        file.write_all(&serialized)?;
        Ok(())
    })();
    if let Err(error) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("replacing {}", path.display()));
    }
    Ok(result)
}

#[cfg(unix)]
fn lock_at(path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let lock_path = path.with_extension("lock");
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    // SAFETY: lock is an open fd; flock has no other preconditions.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        bail!(
            "locking {}: {}",
            lock_path.display(),
            std::io::Error::last_os_error()
        );
    }
    Ok(lock)
}

#[cfg(not(unix))]
fn lock_at(_path: &Path) -> Result<()> {
    Ok(())
}

/// File-backed `DescriptionStore` rooted at the daemon data directory.
pub struct FsDescriptions {
    path: PathBuf,
}

impl FsDescriptions {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: path_in(data_dir),
        }
    }
}

#[async_trait]
impl DescriptionStore for FsDescriptions {
    async fn known_run_ids(&self) -> Result<HashSet<String>> {
        // Blocking file IO runs on the blocking pool; callers are job or
        // backend tasks, never the capture loop.
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            Ok(load_at::<std::collections::HashMap<String, Value>>(&path)
                .into_keys()
                .collect())
        })
        .await
        .context("descriptions read task failed")?
    }

    async fn save_ai_caption(&self, run_id: &str, description: &str) -> Result<bool> {
        let path = self.path.clone();
        let run_id = run_id.to_string();
        let description = description.to_string();
        tokio::task::spawn_blocking(move || {
            update_at::<serde_json::Map<String, Value>, _>(&path, |data| {
                if data.contains_key(&run_id) {
                    return Ok(false);
                }
                data.insert(
                    run_id.clone(),
                    json!({
                        "runId": run_id,
                        "description": description,
                        "source": "ai",
                        "updatedAt": super::runtime::SystemClock.now_iso(),
                    }),
                );
                Ok(true)
            })
        })
        .await
        .context("descriptions write task failed")?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_at_serializes_and_preserves_existing_entries() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(CAPTURE_DESCRIPTIONS_FILE);
        std::fs::write(
            &path,
            r#"{"a":{"runId":"a","description":"mine","source":"user","updatedAt":"now"}}"#,
        )
        .unwrap();

        let inserted = update_at::<serde_json::Map<String, Value>, _>(&path, |data| {
            if data.contains_key("b") {
                return Ok(false);
            }
            data.insert("b".into(), json!({ "description": "model text" }));
            Ok(true)
        })
        .unwrap();
        assert!(inserted);
        let data = load_at::<std::collections::HashMap<String, Value>>(&path);
        assert_eq!(data["a"]["description"], "mine");
        assert_eq!(data["b"]["description"], "model text");
        assert!(dir.path().join("capture_descriptions.lock").exists());
    }

    #[test]
    fn a_failing_update_leaves_the_file_untouched() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(CAPTURE_DESCRIPTIONS_FILE);
        std::fs::write(&path, r#"{"a":{"description":"old"}}"#).unwrap();
        let error = update_at::<serde_json::Map<String, Value>, ()>(&path, |data| {
            data.insert("b".into(), json!({}));
            bail!("callback failed")
        })
        .unwrap_err();
        assert!(error.to_string().contains("callback failed"));
        assert_eq!(
            load_at::<std::collections::HashMap<String, Value>>(&path)["a"]["description"],
            "old"
        );
        assert!(!load_at::<std::collections::HashMap<String, Value>>(&path).contains_key("b"));
    }

    #[test]
    fn invalid_existing_json_is_not_silently_wiped() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(CAPTURE_DESCRIPTIONS_FILE);
        std::fs::write(&path, "{not json").unwrap();
        assert!(
            update_at::<serde_json::Map<String, Value>, _>(&path, |data| {
                data.insert("x".into(), json!({}));
                Ok(())
            })
            .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
    }

    #[tokio::test]
    async fn store_keeps_user_captions_and_reports_known_ids() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = FsDescriptions::new(dir.path());
        std::fs::write(
            store.path.clone(),
            r#"{"a":{"runId":"a","description":"mine","source":"user","updatedAt":"now"}}"#,
        )
        .unwrap();
        assert!(!store.save_ai_caption("a", "model text").await.unwrap());
        assert!(store.save_ai_caption("b", "model text").await.unwrap());
        let data = load_at::<serde_json::Map<String, Value>>(&store.path);
        assert_eq!(data["a"]["description"], "mine");
        assert_eq!(data["b"]["description"], "model text");
        assert_eq!(data["b"]["source"], "ai");
        let known = store.known_run_ids().await.unwrap();
        assert!(known.contains("a") && known.contains("b"));
    }
}
