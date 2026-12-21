//! Process coordination for the daemon lifecycle.
//!
//! The pid file is mutable input: PIDs are recycled and any process can write
//! it. These helpers prove the file is private and owned by this user before
//! its value is trusted.

use anyhow::{Context, Result, bail};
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

/// Signal the daemon identified by `<data_dir>/daemon.pid` to reload config.
///
/// The pid file is mutable input and PIDs are recycled, so the target is
/// pinned with a pidfd and verified before any signal is sent. Accepted
/// targets are an external HyprRecal daemon process, or this same process
/// when it hosts the embedded daemon. Self reloads are delivered in-process
/// so no OS signal can hit the default action before the handler is installed.
pub fn signal_reload(data_dir: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;

        let pid = read_private_pid(data_dir)?;

        // SAFETY: pidfd_open returns a new fd or -1; no memory is written.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if fd < 0 {
            bail!("daemon not running: {}", std::io::Error::last_os_error());
        }
        let fd = fd as libc::c_int;
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let argv0 = cmdline.split(|b| *b == 0).next().unwrap_or_default();
        let name = Path::new(std::ffi::OsStr::from_bytes(argv0))
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let is_self = pid == std::process::id() as i32;
        if !trusted_daemon_name(name, is_self) {
            // SAFETY: fd was returned by pidfd_open and has not been closed.
            unsafe { libc::close(fd) };
            bail!("pid {pid} ({name}) is not a HyprRecal daemon");
        }
        if is_self {
            // SAFETY: fd was returned by pidfd_open and has not been closed.
            unsafe { libc::close(fd) };
            // Deliver directly to the reload subscribers in this process.
            // Sending SIGUSR2 to ourselves before the handler is installed
            // would terminate the app with the default signal action.
            if notify_reload() {
                return Ok(());
            }
            bail!("daemon is not running in this process");
        }

        // SAFETY: fd is an open pidfd and null siginfo requests default delivery.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd,
                libc::SIGUSR2,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        let failed = (rc != 0).then(std::io::Error::last_os_error);
        // SAFETY: fd was returned by pidfd_open and is closed once.
        unsafe { libc::close(fd) };
        if let Some(error) = failed {
            bail!("could not signal daemon: {error}");
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn trusted_daemon_name(name: &str, is_self: bool) -> bool {
    if is_self || name == "hyprrecal-daemon" {
        return true;
    }
    matches!(
        name,
        "HyprRecal" | "hyprrecal-desktop" | "hyprrecal-desktop-native"
    ) || name.starts_with("nsh-app-hyprrecal-")
}

/// Process-wide SIGUSR2 fan-out. The embedded app can call `run()` again
/// after stopping the daemon, so a one-shot install would leave later runs
/// without config reload. The handler is installed once and every active
/// receiver is notified.
struct ReloadHub {
    subscribers: std::sync::Mutex<Vec<tokio::sync::mpsc::Sender<()>>>,
}

static RELOAD_HUB: std::sync::OnceLock<ReloadHub> = std::sync::OnceLock::new();
static RELOAD_INIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn reload_hub() -> Result<&'static ReloadHub> {
    if let Some(hub) = RELOAD_HUB.get() {
        return Ok(hub);
    }
    let _guard = RELOAD_INIT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(hub) = RELOAD_HUB.get() {
        return Ok(hub);
    }
    let mut signals = signal_hook::iterator::Signals::new([libc::SIGUSR2])
        .context("installing SIGUSR2 reload handler")?;
    let hub = RELOAD_HUB.get_or_init(|| ReloadHub {
        subscribers: std::sync::Mutex::new(Vec::new()),
    });
    std::thread::spawn(move || {
        for _ in signals.forever() {
            notify_reload();
        }
    });
    Ok(hub)
}

/// Deliver a reload request to every active subscriber in this process.
/// Returns false when no daemon run is listening.
fn notify_reload() -> bool {
    let Some(hub) = RELOAD_HUB.get() else {
        return false;
    };
    let mut subscribers = hub
        .subscribers
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let mut delivered = false;
    subscribers.retain(|tx| match tx.try_send(()) {
        // Keep a full queue: the receiver is alive and will drain it.
        Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
            delivered = true;
            true
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
    });
    delivered
}

pub fn install_reload_handler() -> Result<tokio::sync::mpsc::Receiver<()>> {
    let hub = reload_hub()?;
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    hub.subscribers
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .push(tx);
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hyprrecal-process-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn trusted_process_names_cover_external_and_embedded_binaries() {
        assert!(trusted_daemon_name("hyprrecal-daemon", false));
        assert!(trusted_daemon_name("HyprRecal", false));
        assert!(trusted_daemon_name("hyprrecal-desktop", false));
        assert!(trusted_daemon_name("hyprrecal-desktop-native", false));
        assert!(trusted_daemon_name(
            "nsh-app-hyprrecal-desktop-native-rust-linux",
            false
        ));
        // The current process may have any binary name (for example an NSH
        // development host binary).
        assert!(trusted_daemon_name(
            "nsh-app-hyprrecal-desktop-native-rust-linux",
            true
        ));
        assert!(trusted_daemon_name("sleep", true));
        assert!(!trusted_daemon_name("sleep", false));
    }

    #[test]
    fn self_reload_notifies_the_embedded_daemon_without_os_signal() {
        let dir = temp_dir("self-reload");
        let mut rx = install_reload_handler().unwrap();
        let pid_path = dir.join("daemon.pid");
        std::fs::write(&pid_path, std::process::id().to_string()).unwrap();
        std::fs::set_permissions(&pid_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        signal_reload(&dir).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut got = false;
        while std::time::Instant::now() < deadline && !got {
            got = rx.try_recv().is_ok();
            if !got {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert!(got, "embedded daemon did not receive the reload request");
    }

    #[test]
    fn pid_file_must_be_regular_and_private() {
        let dir = temp_dir("private");
        let pid_path = dir.join("daemon.pid");

        std::fs::write(&pid_path, "1").unwrap();
        std::fs::set_permissions(&pid_path, std::fs::Permissions::from_mode(0o666)).unwrap();
        let err = signal_reload(&dir).unwrap_err().to_string();
        assert!(err.contains("group/world writable"), "{err}");

        std::fs::set_permissions(&pid_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let target = dir.join("real.pid");
        std::fs::write(&target, "1").unwrap();
        std::fs::remove_file(&pid_path).unwrap();
        symlink(&target, &pid_path).unwrap();
        let err = signal_reload(&dir).unwrap_err().to_string();
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn reload_handler_notifies_every_active_run() {
        let mut first = install_reload_handler().unwrap();
        let mut second = install_reload_handler().unwrap();
        // SAFETY: SIGUSR2 is handled process-wide by the reload hub.
        assert_eq!(
            unsafe { libc::kill(std::process::id() as i32, libc::SIGUSR2) },
            0
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut first_got = false;
        let mut second_got = false;
        while std::time::Instant::now() < deadline && !(first_got && second_got) {
            first_got |= first.try_recv().is_ok();
            second_got |= second.try_recv().is_ok();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(first_got, "first run did not receive SIGUSR2");
        assert!(second_got, "second run did not receive SIGUSR2");
    }

    #[test]
    fn unrelated_process_pid_is_not_signalled() {
        let dir = temp_dir("unrelated");
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid_path = dir.join("daemon.pid");
        std::fs::write(&pid_path, child.id().to_string()).unwrap();
        std::fs::set_permissions(&pid_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let err = signal_reload(&dir).unwrap_err().to_string();
        assert!(err.contains("is not a HyprRecal daemon"), "{err}");
        // A stray SIGUSR2 would have terminated `sleep`.
        assert!(child.try_wait().unwrap().is_none());
        let _ = child.kill();
        let _ = child.wait();
    }
}
