//! Cross-process advisory lock protecting the LevelDB event log.
//!
//! The daemon holds the exclusive lock for its whole lifetime. Destructive
//! maintenance (deleting the local log) acquires the same lock before probing
//! liveness and removing the directory, so a daemon cannot start in between
//! the check and the deletion. The OS releases the lock if the daemon exits or
//! crashes, so a stale pid file never blocks recovery.

use anyhow::{Context, Result, bail};
use std::{
    fs::{File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
};

/// Exclusive lock on the directory that holds the event log.
#[derive(Debug)]
pub struct EventLogLock {
    _file: File,
}

impl EventLogLock {
    /// Sibling lock file path, e.g. `.../leveldb.lock` for `.../leveldb`.
    pub fn path_for(db_path: &Path) -> PathBuf {
        let mut path = db_path.as_os_str().to_os_string();
        path.push(".lock");
        PathBuf::from(path)
    }

    /// Acquire the exclusive lock without waiting.
    ///
    /// Fails if another daemon or a deletion holds it; callers fail closed
    /// instead of touching a live event log.
    pub fn try_acquire(db_path: &Path) -> Result<Self> {
        let path = Self::path_for(db_path);
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = options
            .open(&path)
            .with_context(|| format!("opening event log lock {}", path.display()))?;
        if !file
            .metadata()
            .with_context(|| format!("checking event log lock {}", path.display()))?
            .is_file()
        {
            bail!("event log lock {} is not a regular file", path.display());
        }
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => {
                bail!("event log is in use by a running daemon or another operation")
            }
            Err(TryLockError::Error(error)) => {
                Err(error).with_context(|| format!("locking {}", path.display()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-lock-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lock_is_exclusive_and_released_on_drop() {
        let dir = temp_dir("exclusive");
        let db = dir.join("leveldb");
        assert_eq!(EventLogLock::path_for(&db), dir.join("leveldb.lock"));

        let first = EventLogLock::try_acquire(&db).unwrap();
        let error = EventLogLock::try_acquire(&db).unwrap_err().to_string();
        assert!(error.contains("in use"), "{error}");
        drop(first);

        let second = EventLogLock::try_acquire(&db).unwrap();
        drop(second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_file_respects_custom_db_path_and_rejects_symlink() {
        let dir = temp_dir("custom");
        let db = dir.join("custom").join("events");
        let lock = EventLogLock::try_acquire(&db).unwrap();
        assert!(dir.join("custom").join("events.lock").is_file());
        drop(lock);

        let target = dir.join("target");
        std::fs::write(&target, b"x").unwrap();
        let linked_db = dir.join("linked");
        std::os::unix::fs::symlink(&target, EventLogLock::path_for(&linked_db)).unwrap();
        assert!(EventLogLock::try_acquire(&linked_db).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
