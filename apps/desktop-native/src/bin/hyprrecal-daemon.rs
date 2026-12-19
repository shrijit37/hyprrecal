#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use hyprrecal_desktop_native::adapters::api::PostgresSink;
use hyprrecal_desktop_native::daemon::{config, ipc, query, run as daemon_run};
use std::{
    io::{Read, Write},
    path::PathBuf,
    time::Duration,
};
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
    /// Trigger a custom summary for the trailing N minutes in a running daemon
    Summarize {
        /// Length of the summary window in minutes (1-43200)
        #[arg(long, default_value_t = 60)]
        minutes: u32,
        /// Short reason recorded in logs (no secrets)
        #[arg(long, default_value = "custom")]
        reason: String,
    },
    /// Run the stdio MCP server exposing capture memory tools
    McpServer,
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
    let paths = hyprrecal_desktop_native::adapters::runtime::paths_from_env();
    let config_path = cli.config.unwrap_or_else(|| paths.config_path.clone());
    let cfg = Config::load_or_default(&config_path)?;
    let secrets: std::sync::Arc<dyn hyprrecal_desktop_native::daemon::ports::SecretSource> =
        std::sync::Arc::new(hyprrecal_desktop_native::adapters::runtime::EnvSecrets);
    // The environment variable is an override, not a replacement: when its
    // name is set but the secret is absent, fall back to the configured URI.
    let resolved_uri = cfg.database.resolved_uri(secrets.as_ref());

    match cli.command.unwrap_or(Commands::Run) {
        Commands::Run => daemon_run::run_with(
            cfg,
            config_path,
            paths,
            std::sync::Arc::new(hyprrecal_desktop_native::adapters::runtime::SystemClock),
        ),
        Commands::Check => check(&cfg, &config_path),
        Commands::ReloadConfig => reload_config(&config_path),
        Commands::MigrateDb => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            rt.block_on(PostgresSink::new(&cfg, resolved_uri).migrate())?;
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
        Commands::Summarize { minutes, reason } => {
            if !(1..=43_200).contains(&minutes) {
                bail!("minutes must be between 1 and 43200");
            }
            if cfg.llm.endpoint.trim().is_empty() {
                bail!("llm.endpoint is not configured; custom summaries need the LLM endpoint");
            }
            trigger_summary(&cfg, minutes, &reason)?;
            Ok(())
        }
        Commands::McpServer => hyprrecal_desktop_native::adapters::mcp_server::run_stdio(
            &hyprrecal_desktop_native::adapters::mcp_server::ServerDeps {
                cfg: cfg.clone(),
                data_dir: paths.data_dir.clone(),
                secrets: secrets.clone(),
            },
        ),
        Commands::Query {
            from_ms,
            to_ms,
            event_type,
            limit,
        } => {
            let db_path = cfg.event_log_dir_in(&paths.data_dir);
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
    println!("capture mode: {}", cfg.capture.mode);
    println!("capture interval: {}s", cfg.capture.interval_secs);
    println!("diff algorithm: {}", cfg.diff.algorithm);
    println!("skip builtins: {}", cfg.privacy.use_builtin_skip_rules);
    println!("skip fullscreen: {}", cfg.privacy.skip_fullscreen);
    println!(
        "database configured: {}",
        cfg.database.configured_uri().is_some()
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

/// Send `POST /summary?minutes=N&reason=...` to a running daemon over its
/// user-only Unix socket and print the accepted response.
fn trigger_summary(cfg: &Config, minutes: u32, reason: &str) -> Result<()> {
    use std::os::unix::net::UnixStream;
    let paths = hyprrecal_desktop_native::adapters::runtime::paths_from_env();
    let path = ipc::socket_path(cfg, &paths.data_dir);
    let mut stream = UnixStream::connect(&path)
        .with_context(|| format!("connecting to daemon IPC at {}", path.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let encoded_reason = ipc::encode_query_component(reason);
    let request = format!(
        "POST /summary?minutes={minutes}&reason={encoded_reason} HTTP/1.1\r\nHost: hyprrecal\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        let read = stream.read(&mut buf)?;
        if read == 0 {
            break;
        }
        if raw.len().saturating_add(read) > 64 * 1024 {
            bail!("daemon IPC response too large");
        }
        raw.extend_from_slice(&buf[..read]);
    }
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_ref(), ""));
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status) {
        bail!(
            "daemon rejected summary trigger (HTTP {status}): {}",
            body.trim()
        );
    }
    println!("{}", body.trim());
    Ok(())
}

fn reload_config(path: &std::path::Path) -> Result<()> {
    Config::load(path)?;
    let paths = hyprrecal_desktop_native::adapters::runtime::paths_from_env();
    daemon_run::signal_reload(&paths.data_dir)?;
    info!(path = %path.display(), "sent config reload signal");
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "reload signal sent to daemon")?;
    Ok(())
}
