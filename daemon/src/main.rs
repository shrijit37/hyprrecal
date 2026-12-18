use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use hyprrecal_daemon::{api::PostgresSink, config, query, run as daemon_run};
use std::{io::Write, path::PathBuf};
use tracing::info;

use config::Config;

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
    /// Apply PostgreSQL migrations (needs DATABASE_URL or database.uri)
    MigrateDb,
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
        Commands::Run => daemon_run::run(cfg, config_path),
        Commands::Check => check(&cfg, &config_path),
        Commands::ReloadConfig => reload_config(&config_path),
        Commands::MigrateDb => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            rt.block_on(PostgresSink::new(&cfg).migrate())?;
            println!("database schema ready");
            Ok(())
        }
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

fn check(cfg: &Config, path: &std::path::Path) -> Result<()> {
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

fn reload_config(path: &std::path::Path) -> Result<()> {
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
