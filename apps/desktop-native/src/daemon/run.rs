use anyhow::{Context, Result, bail};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};
use tracing::{error, info, warn};
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

use crate::adapters::runtime::{EnvSecrets, SystemClock, paths_from_env};
use crate::adapters::{
    api::ApiAdapters,
    artifacts::FsArtifacts,
    descriptions::FsDescriptions,
    query,
    store::{Store, TAIL_CAP},
};
use crate::daemon::ports::{DaemonDeps, WorkerAdapters};
use crate::daemon::{
    config::Config, ipc, lock::EventLogLock, pipeline, ports::SharedStore, process,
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
    let paths = paths_from_env();
    run_with(cfg, config_path, paths, Arc::new(SystemClock))
}

/// Composition root for the daemon. Environment variables are read exactly
/// once into `paths`; everything downstream receives resolved values and
/// injected adapters.
pub fn run_with(
    cfg: Config,
    config_path: PathBuf,
    paths: crate::daemon::ports::Paths,
    clock: Arc<dyn crate::daemon::ports::Clock>,
) -> Result<()> {
    init_tracing(&cfg)?;
    cfg.validate()?;

    let data_dir = paths.data_dir.clone();
    // Screenshots, OCR text, and the event log are private: keep the data
    // directory owner-only regardless of the process umask.
    crate::adapters::artifacts::ensure_private_dir(&data_dir)?;
    let db_path = cfg.event_log_dir_in(&data_dir);
    // Held for the daemon's whole lifetime. Deletion takes this same lock
    // around its liveness probe and remove, closing the start/delete race.
    let _event_log_lock = EventLogLock::try_acquire(&db_path)?;
    crate::adapters::artifacts::ensure_private_dir(&db_path)?;
    write_pid_file(&data_dir)?;
    // Every failure after this point must remove the pid file, otherwise a
    // failed embedded-daemon start leaves a live pid pointing at the GUI and
    // blocks later autostart/retry and privacy deletion.
    let mut pid_guard = PidFileGuard::new(data_dir.clone());

    let seed_since = clock.now_ms() - 86_400_000;
    let seed = if db_path.join("CURRENT").exists() {
        query::query_logs_tail(&db_path, Some(seed_since), TAIL_CAP).unwrap_or_default()
    } else {
        Vec::new()
    };
    // The activity bar needs the whole 24-hour window, not the bounded event
    // tail. Fold the relevant records once before the store opens its handle.
    let mut activity = crate::daemon::activity::ActivityTracker::new();
    let window_start = clock.now_ms() - crate::daemon::activity::WINDOW_MS;
    if db_path.join("CURRENT").exists() {
        if let Err(e) = query::fold_activity(&db_path, Some(window_start), None, &mut activity) {
            warn!(error = %e, "could not seed activity window");
        } else {
            activity.extend_active_to_window_start(window_start);
        }
    }
    let ipc_path = ipc::socket_path(&cfg, &data_dir);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let result = rt.block_on(async move {
        // Resolve the database URI once through the secret-source port so
        // nothing downstream reads the environment. Apply pending PostgreSQL
        // migrations before writes start. Failure is not fatal: the LevelDB
        // log stays the source of truth.
        let secrets: Arc<dyn crate::daemon::ports::SecretSource> = Arc::new(EnvSecrets);
        // One precedence rule for the whole daemon: env override, then the
        // configured URI.
        let resolved_uri = cfg.database.resolved_uri(secrets.as_ref());
        let sink = crate::adapters::api::PostgresSink::new(&cfg, resolved_uri.clone());
        if sink.enabled() {
            match sink.migrate().await {
                Ok(()) => info!("postgres schema ready"),
                Err(e) => warn!(error = %e, "postgres migration failed; keeping LevelDB records"),
            }
        }
        let store: SharedStore = Arc::new(Store::open_with_clock(&db_path, clock.clone())?);
        store.init().await?;
        store.seed_tail(seed).await?;
        store.seed_activity(activity).await;
        store.append_now_json("daemon_start", &serde_json::json!({
            "pid": std::process::id(),
            "config_path": config_path.display().to_string(),
            "version": env!("CARGO_PKG_VERSION"),
        })).await?;

        let (config_tx, config_rx) = tokio::sync::watch::channel(cfg.clone());
        let ipc_config_rx = config_rx.clone();
        let api = Arc::new(
            ApiAdapters::new(
                cfg.clone(),
                store.clone(),
                secrets.clone(),
                data_dir.clone(),
            )?
            .with_config(config_rx.clone()),
        );
        // Local model manager: downloads, deletes, and status for the Settings
        // page. Owns `models/` under the data directory.
        let model_manager = Arc::new(crate::daemon::model_manager::ModelManager::new(
            data_dir.clone(),
            store.clone(),
            clock.clone(),
        ));
        // Both provider paths are wired once. The routing adapters read the
        // live config per call, so a reload that flips local/http or changes
        // model_id or threads applies without a restart.
        let readiness_ocr = crate::adapters::local_embeddings::LocalModelReadiness::new(
            data_dir.clone(),
            crate::adapters::local_embeddings::ConfigSection::Ocr,
            config_rx.clone(),
        );
        let readiness_embed = crate::adapters::local_embeddings::LocalModelReadiness::new(
            data_dir.clone(),
            crate::adapters::local_embeddings::ConfigSection::Embeddings,
            config_rx.clone(),
        );
        let ocr_adapter: Arc<dyn crate::daemon::ports::OcrClient> =
            Arc::new(crate::adapters::provider::RoutingOcrClient::new(
                Arc::new(crate::adapters::local_ocr::LocalOcrClient::new(readiness_ocr)),
                api.clone(),
                config_rx.clone(),
            ));
        let embeddings_adapter: Arc<dyn crate::daemon::ports::EmbeddingClient> = Arc::new(
            crate::adapters::provider::RoutingEmbeddingClient::new(
                Arc::new(crate::adapters::local_embeddings::LocalEmbeddingClient::new(
                    readiness_embed,
                )),
                api.clone(),
                config_rx,
            ),
        );
        let deps = DaemonDeps {
            clock: clock.clone(),
            secrets: secrets.clone(),
            artifacts: Arc::new(FsArtifacts::new(data_dir.clone())),
            descriptions: Arc::new(FsDescriptions::new(&data_dir)),
            workers: WorkerAdapters {
                ocr: ocr_adapter,
                embeddings: embeddings_adapter,
                vector: api.clone(),
                llm: api.clone(),
            },
            focus: Some(Arc::new(
                crate::adapters::hyprland::FocusInference::new(&cfg, clock.clone())?,
            )),
        };
        let mut engine = pipeline::Pipeline::new(cfg.clone(), deps, store.clone(), config_tx)?;
        let job_commands = engine.job_commands();
        let (ipc_listener, ipc_path) = ipc::bind(&ipc_path)?;
        let (ipc_shutdown_tx, ipc_shutdown_rx) = tokio::sync::watch::channel(false);
        let ipc_task = tokio::spawn(ipc::serve(
            ipc_listener,
            store.clone(),
            ipc_config_rx,
            clock.clone(),
            Some(job_commands),
            Some(model_manager.clone()),
            ipc_shutdown_rx,
        ));
        let mut reload_rx = install_reload_handler()?;

        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;

        // Two-phase loop: only the wait for a capture slot is cancellable.
        // Once a slot is claimed, the capture runs to completion so a config
        // reload never drops it mid-flight; a reload that arrives meanwhile
        // stays queued and applies at the next boundary.
        let mut reload_requested = false;
        loop {
            tokio::select! {
                _ = sigterm.recv() => { info!("SIGTERM received"); break; }
                _ = sigint.recv() => { info!("SIGINT received"); break; }
                Some(()) = reload_rx.recv(), if !reload_requested => {
                    reload_requested = true;
                }
                _ = engine.wait_for_slot(), if !reload_requested => {
                    if let Err(e) = engine.capture_tick().await {
                        error!(error = %e, "capture tick failed");
                        store.append_now_json("daemon_error", &serde_json::json!({"error": e.to_string()})).await?;
                    }
                }
            }
            if reload_requested {
                reload_requested = false;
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
        }

        engine.shutdown().await?;
        // Stop accepting IPC connections and wait for in-flight handlers to
        // exit before the manager and store shut down. A handler that is
        // still reading a request is cancelled; no handler can start a
        // download or touch the store after this point.
        let _ = ipc_shutdown_tx.send(true);
        match ipc_task.await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => warn!(error = %error, "IPC task stopped with an error"),
            Err(error) => warn!(error = %error, "IPC task failed"),
        }
        // The manager rejects new actions once shutdown starts and cancels
        // and joins any in-flight download before the store closes.
        model_manager.shutdown().await;
        let _ = tokio::fs::remove_file(&ipc_path).await;
        store.append_now_json("daemon_stop", &serde_json::json!({"pid": std::process::id()})).await?;
        store.flush().await?;
        store.close().await?;
        let _ = std::fs::remove_file(process::pid_file(&data_dir));
        Ok(())
    });
    if result.is_ok() {
        // The normal shutdown path already removed the file; avoid a later
        // guard drop unlinking a pid file written by a fresh daemon.
        pid_guard.disarm();
    }
    result
}

/// Removes the daemon pid file on every early return from `run`.
struct PidFileGuard {
    path: PathBuf,
    armed: bool,
}

impl PidFileGuard {
    fn new(data_dir: PathBuf) -> Self {
        Self {
            path: process::pid_file(&data_dir),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PidFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn write_pid_file(data_dir: &Path) -> Result<()> {
    let path = process::pid_file(data_dir);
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
/// targets are an external HyprRecal daemon process, or this same process
/// when it hosts the embedded daemon. Self reloads are delivered in-process
/// so no OS signal can hit the default action before the handler is installed.
pub fn signal_reload(data_dir: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;

        let pid = process::read_private_pid(data_dir)?;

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

fn install_reload_handler() -> Result<tokio::sync::mpsc::Receiver<()>> {
    let hub = reload_hub()?;
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    hub.subscribers
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .push(tx);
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
    fn startup_failure_removes_the_pid_file() {
        let dir = temp_dir("startup-failure");
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let mut cfg = Config::default();
        cfg.daemon.sock_path = Some(blocker.join("ipc.sock"));

        // Paths are injected: no process-environment mutation.
        let paths = crate::daemon::ports::Paths {
            data_dir: dir.clone(),
            config_path: dir.join("config.json"),
        };
        let result = run_with(
            cfg,
            dir.join("config.json"),
            paths,
            Arc::new(crate::adapters::runtime::FixedClock(0)),
        );
        assert!(result.is_err(), "startup unexpectedly succeeded");
        assert!(
            !dir.join("daemon.pid").exists(),
            "failed startup left a stale daemon.pid"
        );
        let _ = std::fs::remove_dir_all(&dir);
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
