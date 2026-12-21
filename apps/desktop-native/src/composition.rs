use anyhow::{Context, Result};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};
use tracing::{error, info, warn};
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

use crate::adapters::process::install_reload_handler;
use crate::adapters::runtime::{EnvSecrets, SystemClock, paths_from_env};
use crate::adapters::{
    api::ApiAdapters,
    artifacts::FsArtifacts,
    descriptions::FsDescriptions,
    query,
    store::{Store, TAIL_CAP},
};
use crate::adapters::{ipc_server as ipc, lock::EventLogLock, process};
use crate::daemon::ports::{DaemonDeps, WorkerAdapters};
use crate::daemon::{config::Config, pipeline, ports::SharedStore};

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
    let data_dir = paths.data_dir.clone();
    let metadata: Arc<dyn crate::daemon::ports::ModelMetadata> = Arc::new(
        crate::adapters::metadata::FileModelMetadata::new(data_dir.clone()),
    );
    cfg.validate_with(metadata.as_ref())?;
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
                metadata.clone(),
            )?
            .with_config(config_rx.clone()),
        );
        // Local model manager: downloads, deletes, and status for the Settings
        // page. Owns `models/` under the data directory.
        let model_repo = Arc::new(crate::adapters::model_repository::FsModelRepository::new(
            data_dir.clone(),
        ));
        let model_manager = Arc::new(crate::daemon::model_manager::ModelManager::new(
            model_repo,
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
            metadata: metadata.clone(),
            runs: api.clone(),
            screenshots: Arc::new(crate::adapters::capture::CommandCapture::new(
                &cfg,
                clock.clone(),
            )),
            images: Arc::new(crate::adapters::capture::PngEncoder),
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
                match crate::adapters::config_store::load(&config_path, metadata.as_ref()).and_then(|new_cfg| {
                    new_cfg.validate_with(metadata.as_ref())?;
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-run-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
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
}
