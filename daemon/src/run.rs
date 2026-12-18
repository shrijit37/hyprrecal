use anyhow::Result;
use std::{path::PathBuf, sync::Arc};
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
    std::fs::write(data_dir.join("daemon.pid"), std::process::id().to_string())?;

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
