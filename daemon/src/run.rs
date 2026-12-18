use anyhow::{Context, Result, bail};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};
use tracing::{error, info, warn};
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

use crate::{
    config::Config,
    ipc, pipeline, query,
    store::{SharedStore, Store},
};

pub fn init_tracing(cfg: &Config) -> Result<()> {
    let filter =
        EnvFilter::try_new(&cfg.daemon.log_level).unwrap_or_else(|_| EnvFilter::new("info"));
    let registry = tracing_subscriber::registry().with(filter);
    // Ignore error when a subscriber is already installed (e.g. GUI process).
    if cfg.daemon.log_json {
        let _ = registry.with(fmt::layer().json()).try_init();
    } else {
        let _ = registry
            .with(fmt::layer().with_target(false).compact())
            .try_init();
    }
    Ok(())
}

pub fn run(cfg: Config, config_path: PathBuf) -> Result<()> {
    init_tracing(&cfg)?;
    cfg.validate()?;

    let data_dir = Config::data_dir();
    std::fs::create_dir_all(&data_dir)?;
    let db_path = cfg
        .daemon
        .db_path
        .clone()
        .unwrap_or_else(|| data_dir.join("leveldb"));
    std::fs::create_dir_all(&db_path)?;
    write_pid_file(&data_dir)?;

    let seed_since = chrono::Utc::now().timestamp_millis() - 86_400_000;
    let seed = if db_path.join("CURRENT").exists() {
        query::query_logs_tail(&db_path, Some(seed_since), crate::store::TAIL_CAP)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let ipc_path = ipc::socket_path(&cfg);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async move {
        // Apply pending PostgreSQL migrations before writes start. Failure is
        // not fatal: the LevelDB log stays the source of truth.
        let sink = crate::api::PostgresSink::new(&cfg);
        if sink.enabled() {
            match sink.migrate().await {
                Ok(()) => info!("postgres schema ready"),
                Err(e) => warn!(error = %e, "postgres migration failed; keeping LevelDB records"),
            }
        }
        let store: SharedStore = Arc::new(Store::open(&db_path)?);
        store.init().await?;
        store.seed_tail(seed).await?;
        store.append_now("daemon_start", &serde_json::json!({
            "pid": std::process::id(),
            "config_path": config_path.display().to_string(),
            "version": env!("CARGO_PKG_VERSION"),
        })).await?;

        let (ipc_listener, ipc_path) = ipc::bind(&ipc_path)?;
        let ipc_task = tokio::spawn(ipc::serve(ipc_listener, store.clone(), Arc::new(cfg.clone())));

        let mut engine = pipeline::Pipeline::new(cfg.clone(), store.clone()).await?;
        let mut reload_rx = install_reload_handler()?;

        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;

        loop {
            tokio::select! {
                _ = sigterm.recv() => { info!("SIGTERM received"); break; }
                _ = sigint.recv() => { info!("SIGINT received"); break; }
                _ = reload_rx.recv() => {
                    match Config::load(&config_path).and_then(|new_cfg| {
                        new_cfg.validate()?;
                        Ok(new_cfg)
                    }) {
                        Ok(new_cfg) => match engine.update_config(new_cfg).await {
                            Ok(()) => info!("config reloaded"),
                            Err(e) => warn!(error = %e, "config reload failed, keeping previous"),
                        },
                        Err(e) => warn!(error = %e, "config reload failed, keeping previous"),
                    }
                }
                result = engine.tick() => {
                    if let Err(e) = result {
                        error!(error = %e, "capture tick failed");
                        store.append_now("daemon_error", &serde_json::json!({"error": e.to_string()})).await?;
                    }
                }
            }
        }

        engine.shutdown().await?;
        ipc_task.abort();
        let _ = tokio::fs::remove_file(&ipc_path).await;
        store.append_now("daemon_stop", &serde_json::json!({"pid": std::process::id()})).await?;
        store.flush().await?;
        store.close().await?;
        let _ = std::fs::remove_file(data_dir.join("daemon.pid"));
        Ok(())
    })
}

fn write_pid_file(data_dir: &Path) -> Result<()> {
    let path = data_dir.join("daemon.pid");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&path)
        .with_context(|| format!("writing {}", path.display()))?;
    write!(file, "{}", std::process::id())?;
    Ok(())
}

/// Signal the daemon identified by `<data_dir>/daemon.pid` to reload config.
///
/// The pid file is mutable input and PIDs are recycled, so the target is
/// pinned with a pidfd and verified before any signal is sent. Accepted
/// targets are an external `hyprrecal-daemon` process, or this same process
/// when it is the desktop app hosting the embedded daemon.
pub fn signal_reload(data_dir: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;

        let pid_path = data_dir.join("daemon.pid");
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
        if !trusted_daemon_name(name, pid == std::process::id() as i32) {
            // SAFETY: fd was returned by pidfd_open and has not been closed.
            unsafe { libc::close(fd) };
            bail!("pid {pid} ({name}) is not a HyprRecal daemon");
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
    if name == "hyprrecal-daemon" {
        return true;
    }
    is_self
        && matches!(
            name,
            "HyprRecal" | "hyprrecal-desktop" | "hyprrecal-desktop-native"
        )
}

fn install_reload_handler() -> Result<tokio::sync::mpsc::Receiver<()>> {
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    std::thread::spawn(move || {
        use std::sync::atomic::{AtomicBool, Ordering};
        static INSTALLED: AtomicBool = AtomicBool::new(false);
        if INSTALLED.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut signals = signal_hook::iterator::Signals::new([libc::SIGUSR2]).unwrap();
        for _ in signals.forever() {
            let _ = tx.blocking_send(());
        }
    });
    Ok(rx)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-run-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn trusted_process_names_cover_external_and_embedded_binaries() {
        assert!(trusted_daemon_name("hyprrecal-daemon", false));
        assert!(trusted_daemon_name("HyprRecal", true));
        assert!(trusted_daemon_name("hyprrecal-desktop", true));
        assert!(trusted_daemon_name("hyprrecal-desktop-native", true));
        assert!(!trusted_daemon_name("HyprRecal", false));
        assert!(!trusted_daemon_name("sleep", true));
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
