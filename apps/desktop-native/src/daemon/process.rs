//! Process coordination for the daemon lifecycle.
//!
//! The pid file is mutable input: PIDs are recycled and any process can write
//! it. These helpers prove the file is private and owned by this user before
//! its value is trusted.

use std::path::{Path, PathBuf};

/// Path of the daemon pid file.
pub fn pid_file(data_dir: &Path) -> PathBuf {
    data_dir.join("daemon.pid")
}

/// Read the daemon pid after proving the file is a regular file, not
/// group/world writable, and owned by this user.
#[cfg(target_os = "linux")]
pub fn read_private_pid(data_dir: &Path) -> anyhow::Result<i32> {
    use anyhow::{Context, bail};
    use std::os::unix::fs::MetadataExt;

    let pid_path = pid_file(data_dir);
    let meta = std::fs::symlink_metadata(&pid_path)
        .with_context(|| format!("reading {}", pid_path.display()))?;
    if !meta.file_type().is_file() {
        bail!("unsafe daemon pid file: not a regular file");
    }
    if meta.mode() & 0o022 != 0 {
        bail!("unsafe daemon pid file: group/world writable");
    }
    // SAFETY: geteuid takes no pointers and has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } {
        bail!("unsafe daemon pid file: owned by another user");
    }
    let pid: i32 = std::fs::read_to_string(&pid_path)
        .with_context(|| format!("reading {}", pid_path.display()))?
        .trim()
        .parse()
        .context("invalid daemon pid")?;
    if pid <= 0 {
        bail!("invalid daemon pid");
    }
    Ok(pid)
}
