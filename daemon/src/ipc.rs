//! Read-only local IPC for the GUI.
//!
//! The daemon owns LevelDB's process lock, so a second process cannot open the
//! log while capture is running. `AsyncDB` has no iteration API either. This
//! endpoint lets the GUI ask the daemon for its bounded, in-memory event tail
//! over a Unix socket instead. It only ever reads: no writes, no config edits,
//! no secrets. The socket is user-only (`0600`) and lives beside the log.

use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};

use crate::{config::Config, store::SharedStore};

pub const SOCKET_NAME: &str = "ipc.sock";
const MAX_REQUEST_BYTES: usize = 8 * 1024;
const DEFAULT_EVENT_LIMIT: usize = 2_000;
const MAX_EVENT_LIMIT: usize = 5_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Where the GUI expects to find the daemon. `config.daemon.sock_path` wins so
/// a custom setup can override the default data-dir location on both sides.
pub fn socket_path(cfg: &Config) -> PathBuf {
    cfg.daemon
        .sock_path
        .clone()
        .unwrap_or_else(|| Config::data_dir().join(SOCKET_NAME))
}

/// Bind the socket, clearing a stale one from a crashed daemon. Must be called
/// after the LevelDB lock is held, so no other live daemon can be displaced.
pub fn bind(path: &Path) -> Result<(UnixListener, PathBuf)> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating IPC socket dir {}", parent.display()))?;
    }
    if path.exists() {
        std::fs::remove_file(path)
            .with_context(|| format!("removing stale socket {}", path.display()))?;
    }
    let listener = UnixListener::bind(path)
        .with_context(|| format!("binding IPC socket {}", path.display()))?;
    // Local user only: the event tail includes window titles.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok((listener, path.to_path_buf()))
}

/// Accept loop. Runs as a task beside the capture loop; a broken client never
/// takes the daemon down.
pub async fn serve(listener: UnixListener, store: SharedStore, cfg: Arc<Config>) -> Result<()> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let store = store.clone();
        let cfg = cfg.clone();
        tokio::spawn(async move {
            if let Err(error) = handle_client(&mut stream, &store, &cfg).await {
                tracing::warn!(error = %error, "IPC request failed");
            }
        });
    }
}

#[derive(Serialize)]
struct Snapshot<'a> {
    pid: u32,
    config: &'a Config,
    events: Vec<serde_json::Value>,
}

async fn handle_client(stream: &mut UnixStream, store: &SharedStore, cfg: &Config) -> Result<()> {
    let request = read_request(stream).await?;
    let line = request.lines().next().unwrap_or("").trim();
    let (target, limit) = parse_request_line(line)?;
    if target != "/snapshot" {
        let body = r#"{"error":"not found"}"#;
        write_response(stream, 404, "Not Found", body).await?;
        return Ok(());
    }

    let snapshot = Snapshot {
        pid: std::process::id(),
        config: cfg,
        events: store.recent_events(limit).await,
    };
    let body = serde_json::to_string(&snapshot)?;
    write_response(stream, 200, "OK", &body).await
}

/// Returns the path (without query) and the event limit. Only `GET` is served,
/// and only the read-only `/snapshot` resource.
fn parse_request_line(line: &str) -> Result<(&str, usize)> {
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "GET" || target.is_empty() {
        bail!("unsupported IPC request");
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let limit = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("limit="))
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(DEFAULT_EVENT_LIMIT)
        .clamp(1, MAX_EVENT_LIMIT);
    Ok((path, limit))
}

async fn read_request(stream: &mut UnixStream) -> Result<String> {
    let mut reader = BufReader::new(&mut *stream);
    let mut buf = Vec::new();
    loop {
        let mut chunk = Vec::new();
        let read = tokio::time::timeout(REQUEST_TIMEOUT, reader.read_until(b'\n', &mut chunk))
            .await
            .context("IPC request timed out")??;
        if read == 0 {
            break;
        }
        if buf.len().saturating_add(chunk.len()) > MAX_REQUEST_BYTES {
            bail!("IPC request too large");
        }
        buf.extend_from_slice(&chunk);
        if buf.ends_with(b"\r\n\r\n") || buf.ends_with(b"\n\n") {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn write_response(
    stream: &mut UnixStream,
    status: u16,
    reason: &str,
    body: &str,
) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_snapshot_request_with_limit() {
        let (path, limit) = parse_request_line("GET /snapshot?limit=25 HTTP/1.1").unwrap();
        assert_eq!(path, "/snapshot");
        assert_eq!(limit, 25);
    }

    #[test]
    fn defaults_and_clamps_limit() {
        let (path, limit) = parse_request_line("GET /snapshot HTTP/1.1").unwrap();
        assert_eq!(path, "/snapshot");
        assert_eq!(limit, DEFAULT_EVENT_LIMIT);

        let (_, huge) = parse_request_line("GET /snapshot?limit=999999 HTTP/1.1").unwrap();
        assert_eq!(huge, MAX_EVENT_LIMIT);

        let (_, bad) = parse_request_line("GET /snapshot?limit=nope HTTP/1.1").unwrap();
        assert_eq!(bad, DEFAULT_EVENT_LIMIT);
    }

    #[test]
    fn rejects_non_get_and_other_paths() {
        assert!(parse_request_line("POST /snapshot HTTP/1.1").is_err());
        let (path, _) = parse_request_line("GET /config HTTP/1.1").unwrap();
        assert_ne!(path, "/snapshot");
    }
}
