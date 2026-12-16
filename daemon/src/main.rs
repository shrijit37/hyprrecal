use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use hyprrecal_daemon::{config, ipc, pipeline, query, store};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tracing::{error, info, warn};
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

use config::Config;
use store::{SharedStore, Store};

#[derive(Parser, Debug)]
#[command(
    name = "hyprrecal-daemon",
    version,
    about = "Hyprland-first screen memory daemon"
)]
struct Cli {
    /// Path to config.json (env HYPRRECAL_CONFIG)
    #[arg(short, long, global = true, env = "HYPRRECAL_CONFIG")]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run the daemon (default)
    Run,
    /// Validate config and print resolved settings (secrets redacted)
    Check,
    /// Reload config for a running daemon via IPC
    ReloadConfig,
    /// Print the GUI settings schema as JSON
    GuiSchema,
    /// Print a default config document
    InitConfig,
    /// Query recorded LevelDB events (time-backed, newest last)
    Query {
        #[arg(long)]
        from_ms: Option<i64>,
        #[arg(long)]
        to_ms: Option<i64>,
        #[arg(long)]
        event_type: Option<String>,
        #[arg(long, default_value = "50")]
        limit: usize,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let config_path = cli.config.unwrap_or_else(Config::default_path);
    let cfg = Config::load_or_default(&config_path)?;

    match cli.command.unwrap_or(Commands::Run) {
        Commands::Run => run(cfg, config_path),
        Commands::Check => check(&cfg, &config_path),
        Commands::ReloadConfig => reload_config(&config_path),
        Commands::GuiSchema => {
            println!("{}", Config::json_schema()?);
            Ok(())
        }
        Commands::InitConfig => {
            println!("{}", serde_json::to_string_pretty(&Config::default())?);
            Ok(())
        }
        Commands::Query {
            from_ms,
            to_ms,
            event_type,
            limit,
        } => {
            let db_path = cfg
                .daemon
                .db_path
                .clone()
                .unwrap_or_else(|| Config::data_dir().join("leveldb"));
            let rows = query::query_logs(&db_path, from_ms, to_ms, event_type.as_deref(), limit)?;
            println!("{}", serde_json::to_string_pretty(&rows)?);
            Ok(())
        }
    }
}

fn init_tracing(cfg: &Config) -> Result<()> {
    let filter =
        EnvFilter::try_new(&cfg.daemon.log_level).unwrap_or_else(|_| EnvFilter::new("info"));
    let registry = tracing_subscriber::registry().with(filter);
    if cfg.daemon.log_json {
        registry.with(fmt::layer().json()).init();
    } else {
        registry
            .with(fmt::layer().with_target(false).compact())
            .init();
    }
    Ok(())
}

fn check(cfg: &Config, path: &Path) -> Result<()> {
    cfg.validate()?;
    println!("config: {}", path.display());
    println!("status: ok");
    println!("capture interval: {}s", cfg.capture.interval_secs);
    println!("diff algorithm: {}", cfg.diff.algorithm);
    println!("skip builtins: {}", cfg.privacy.use_builtin_skip_rules);
    println!("skip fullscreen: {}", cfg.privacy.skip_fullscreen);
    println!(
        "database configured: {}",
        cfg.database.resolved_uri().is_some()
    );
    println!("ocr enabled: {}", cfg.ocr.enabled);
    println!("embeddings enabled: {}", cfg.embeddings.enabled);
    println!("vector store enabled: {}", cfg.vector_store.enabled);
    println!("llm configured: {}", !cfg.llm.endpoint.is_empty());
    println!("project threshold: {}", cfg.project_tracking.threshold);
    println!(
        "gui settings fields: {}",
        config::GuiSettings::field_metadata().len()
    );
    Ok(())
}

fn reload_config(path: &Path) -> Result<()> {
    // Tauri UI writes config.json and sends SIGUSR2 to the daemon PID from meta.
    // A small control socket is not needed for v1.
    use std::io::Write;
    Config::load(path)?;
    let pid_path = Config::data_dir().join("daemon.pid");
    let pid = std::fs::read_to_string(&pid_path)
        .with_context(|| format!("reading daemon pid {}", pid_path.display()))?;
    let pid: i32 = pid.trim().parse()?;
    unsafe { libc::kill(pid, libc::SIGUSR2) };
    info!(pid, path = %path.display(), "sent config reload signal");
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "reload signal sent to pid {pid}")?;
    Ok(())
}

fn run(cfg: Config, config_path: PathBuf) -> Result<()> {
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

    // Read recent history before taking the exclusive write lock. `DB` drops
    // and releases its lock at the end of this call, so `Store::open` succeeds.
    let seed_since = chrono::Utc::now().timestamp_millis() - 86_400_000;
    let seed = if db_path.join("CURRENT").exists() {
        query::query_logs_tail(&db_path, Some(seed_since), store::TAIL_CAP).unwrap_or_default()
    } else {
        Vec::new()
    };
    let ipc_path = ipc::socket_path(&cfg);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let store: SharedStore = Arc::new(Store::open(&db_path)?);
        store.init().await?;
        store.seed_tail(seed).await?;
        store.append_now("daemon_start", &serde_json::json!({
            "pid": std::process::id(),
            "config_path": config_path.display().to_string(),
            "version": env!("CARGO_PKG_VERSION"),
        })).await?;

        // Bind after the LevelDB lock is held: a stale socket can then only
        // belong to a daemon that is already dead.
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
                    match Config::load(&config_path) {
                        Ok(new_cfg) => {
                            new_cfg.validate()?;
                            engine.update_config(new_cfg).await?;
                            info!("config reloaded");
                        }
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
