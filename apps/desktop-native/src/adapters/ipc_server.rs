//! Read-only local IPC for the GUI.
//!
//! The daemon owns LevelDB's process lock, so a second process cannot open the
//! log while capture is running. `AsyncDB` has no iteration API either. This
//! endpoint lets the GUI ask the daemon for its bounded, in-memory event tail
//! over a Unix socket instead. It only ever reads: no writes, no config edits,
//! no secrets. The socket is user-only (`0600`) and lives beside the log.

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{mpsc, watch},
    task::JoinSet,
};

use crate::daemon::{
    config::Config,
    jobs::JobCommand,
    model_manager::ModelManager,
    ports::{Clock, SharedStore},
};

pub const SOCKET_NAME: &str = "ipc.sock";
const MAX_REQUEST_BYTES: usize = 8 * 1024;
const DEFAULT_EVENT_LIMIT: usize = 2_000;
const MAX_EVENT_LIMIT: usize = 5_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Where the GUI expects to find the daemon. `config.daemon.sock_path` wins so
/// a custom setup can override the default data-dir location on both sides.
/// The data directory comes from the composition root's resolved paths.
pub fn socket_path(cfg: &Config, data_dir: &Path) -> PathBuf {
    crate::daemon::config::resolve_path(cfg.daemon.sock_path.as_deref(), data_dir, SOCKET_NAME)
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
/// takes the daemon down. Setting `shutdown` stops accepting, cancels
/// in-flight handlers, and waits for them before returning, so callers can
/// close the model manager and store without racing handler work.
pub async fn serve(
    listener: UnixListener,
    store: SharedStore,
    cfg: watch::Receiver<Config>,
    clock: Arc<dyn Clock>,
    job_commands: Option<mpsc::Sender<JobCommand>>,
    model_manager: Option<Arc<ModelManager>>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let mut handlers = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            _ = handlers.join_next(), if !handlers.is_empty() => {}
            accepted = listener.accept() => {
                let (mut stream, _) = accepted?;
                let store = store.clone();
                let cfg = cfg.clone();
                let clock = clock.clone();
                let job_commands = job_commands.clone();
                let model_manager = model_manager.clone();
                let handler_shutdown = shutdown.clone();
                let mut wait_shutdown = shutdown.clone();
                handlers.spawn(async move {
                    tokio::select! {
                        biased;
                        _ = wait_shutdown.wait_for(|closed| *closed) => {}
                        result = handle_client(
                            &mut stream,
                            &store,
                            &cfg,
                            clock.as_ref(),
                            job_commands.as_ref(),
                            model_manager.as_ref(),
                            &handler_shutdown,
                        ) => {
                            if let Err(error) = result {
                                tracing::warn!(error = %error, "IPC request failed");
                            }
                        }
                    }
                });
            }
        }
    }
    drop(listener);
    while handlers.join_next().await.is_some() {}
    Ok(())
}

#[derive(Serialize)]
struct Snapshot<'a> {
    pid: u32,
    config: &'a Config,
    events: Vec<serde_json::Value>,
    activity: crate::daemon::activity::ActivityWindow,
    /// Local-model download/install status for the Settings page.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    models: Vec<crate::daemon::model_manager::ModelStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum IpcRequest {
    Snapshot {
        limit: usize,
    },
    Summary {
        minutes: u32,
        reason: String,
    },
    /// `POST /models`: the JSON body carries `{action, model}`.
    Models,
}

/// One model control action: start a download, cancel the active download, or
/// delete an installed model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelAction {
    Download,
    Cancel,
    Delete,
}

impl ModelAction {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "download" => Some(Self::Download),
            "cancel" => Some(Self::Cancel),
            "delete" => Some(Self::Delete),
            _ => None,
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Download => "download",
            Self::Cancel => "cancel",
            Self::Delete => "delete",
        }
    }
}

/// Model actions arrive as a JSON body (second "part" of the request):
/// `{"action": "download", "model": "bge-small-en-v1.5"}`.
fn parse_model_body(body: &str) -> Result<(ModelAction, String)> {
    let raw: serde_json::Value =
        serde_json::from_str(body).context("model action body must be JSON")?;
    let action = raw
        .get("action")
        .and_then(serde_json::Value::as_str)
        .and_then(ModelAction::parse)
        .context("action must be 'download', 'cancel', or 'delete'")?;
    let model = raw
        .get("model")
        .and_then(serde_json::Value::as_str)
        .context("model id is required")?
        .to_string();
    if model.is_empty() || model.len() > 64 {
        bail!("model id is empty or too long");
    }
    Ok((action, model))
}

async fn handle_client(
    stream: &mut UnixStream,
    store: &SharedStore,
    cfg: &watch::Receiver<Config>,
    clock: &dyn Clock,
    job_commands: Option<&mpsc::Sender<JobCommand>>,
    model_manager: Option<&Arc<ModelManager>>,
    shutdown: &watch::Receiver<bool>,
) -> Result<()> {
    let request = match read_request(stream).await {
        Ok(request) => request,
        Err(error) => {
            let body = json!({ "error": error.to_string() }).to_string();
            write_response(stream, 400, "Bad Request", &body).await?;
            return Ok(());
        }
    };
    // Split the request line from an optional POST body. The terminator is
    // "\r\n\r\n" from HTTP clients; accept "\n\n" for hand-rolled callers.
    let (head, body) = if let Some(at) = request.find("\r\n\r\n") {
        (&request[..at], request[at + 4..].trim().to_string())
    } else if let Some(at) = request.find("\n\n") {
        (&request[..at], request[at + 2..].trim().to_string())
    } else {
        (request.as_str(), String::new())
    };
    let line = head.lines().next().unwrap_or("").trim();
    let parsed = match parse_request_line(line) {
        Ok(parsed) => parsed,
        Err(error) => {
            let body = json!({ "error": error.to_string() }).to_string();
            write_response(stream, 400, "Bad Request", &body).await?;
            return Ok(());
        }
    };
    if *shutdown.borrow() {
        // The daemon is stopping. Do not dispatch work or touch the store.
        return Ok(());
    }
    match parsed {
        IpcRequest::Snapshot { limit } => {
            let models = match model_manager {
                Some(manager) => manager.status().await,
                None => Vec::new(),
            };
            // Clone the current reload snapshot; never hold the watch borrow
            // across an await.
            let config = cfg.borrow().clone();
            let snapshot = Snapshot {
                pid: std::process::id(),
                config: &config,
                events: store.recent_events(limit).await,
                activity: store.activity(clock.now_ms(), true).await,
                models,
            };
            let body = serde_json::to_string(&snapshot)?;
            write_response(stream, 200, "OK", &body).await
        }
        IpcRequest::Summary { minutes, reason } => {
            let Some(job_commands) = job_commands else {
                let body = r#"{"error":"job scheduler unavailable"}"#;
                write_response(stream, 503, "Service Unavailable", body).await?;
                return Ok(());
            };
            match job_commands.try_send(JobCommand::Summarize {
                minutes,
                reason: reason.clone(),
            }) {
                Ok(()) => {
                    let body = json!({
                        "accepted": true,
                        "minutes": minutes,
                        "reason": reason,
                    })
                    .to_string();
                    write_response(stream, 202, "Accepted", &body).await
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    let body = r#"{"error":"summary job queue is busy"}"#;
                    write_response(stream, 429, "Too Many Requests", body).await
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    let body = r#"{"error":"job scheduler stopped"}"#;
                    write_response(stream, 503, "Service Unavailable", body).await
                }
            }
        }
        IpcRequest::Models => {
            let Some(manager) = model_manager else {
                let body = r#"{"error":"model manager unavailable"}"#;
                write_response(stream, 503, "Service Unavailable", body).await?;
                return Ok(());
            };
            let (action, model) = match parse_model_body(&body) {
                Ok(parsed) => parsed,
                Err(error) => {
                    let body = json!({ "error": error.to_string() }).to_string();
                    write_response(stream, 400, "Bad Request", &body).await?;
                    return Ok(());
                }
            };
            if *shutdown.borrow() {
                return Ok(());
            }
            let result = match action {
                ModelAction::Download => manager.download(&model).await,
                ModelAction::Cancel => manager.cancel(&model).await,
                ModelAction::Delete => manager.delete(&model).await,
            };
            match result {
                Ok(()) => {
                    let body = json!({
                        "accepted": true,
                        "action": action.as_str(),
                        "model": model,
                    })
                    .to_string();
                    write_response(stream, 202, "Accepted", &body).await
                }
                Err(error) => {
                    let body = json!({
                        "error": error.to_string(),
                        "action": action.as_str(),
                        "model": model,
                    })
                    .to_string();
                    write_response(stream, 409, "Conflict", &body).await
                }
            }
        }
    }
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        pair.split_once('=')
            .filter(|(name, _)| *name == key)
            .map(|(_, value)| value)
    })
}

/// Percent-encode one query-string component. Used by the CLI custom-summary
/// trigger so its reason text cannot inject another query parameter.
pub fn encode_query_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Decode one percent-encoded query-string component. Invalid escapes stay
/// literal and UTF-8 errors are replaced, so malformed input cannot panic.
pub fn decode_query_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push((hi * 16 + lo) as u8);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_request_line(line: &str) -> Result<IpcRequest> {
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method.is_empty() || target.is_empty() {
        bail!("unsupported IPC request");
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    match (method, path) {
        ("GET", "/snapshot") => {
            let limit = query_param(query, "limit")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(DEFAULT_EVENT_LIMIT)
                .clamp(1, MAX_EVENT_LIMIT);
            Ok(IpcRequest::Snapshot { limit })
        }
        ("POST", "/summary") => {
            let minutes = query_param(query, "minutes")
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|minutes| (1..=43_200).contains(minutes))
                .context("summary minutes must be between 1 and 43200")?;
            let reason = query_param(query, "reason")
                .map(decode_query_component)
                .unwrap_or_else(|| "custom".to_string());
            let reason: String = reason
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect();
            Ok(IpcRequest::Summary {
                minutes,
                reason: if reason.is_empty() {
                    "custom".to_string()
                } else {
                    reason
                },
            })
        }
        ("POST", "/models") => Ok(IpcRequest::Models),
        _ => bail!("unsupported IPC request (GET /snapshot, POST /summary, or POST /models)"),
    }
}

/// Read `Content-Length` from the complete header block. Parsing only after
/// the blank-line terminator avoids missing a header split across reads.
fn parse_content_length(headers: &[u8]) -> Result<Option<usize>> {
    // Ignore anything after the header terminator so a body line that looks
    // like a header cannot be parsed as one.
    let header_end = headers
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .or_else(|| headers.windows(2).position(|window| window == b"\n\n"))
        .unwrap_or(headers.len());
    let text = String::from_utf8_lossy(&headers[..header_end]);
    let mut content_length: Option<usize> = None;
    for line in text.lines() {
        let Some((name, raw_value)) = line.split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("content-length") {
            continue;
        }
        if content_length.is_some() {
            bail!("duplicate Content-Length header");
        }
        let value = raw_value.trim();
        content_length = Some(
            value
                .parse::<usize>()
                .with_context(|| format!("invalid Content-Length header: {value}"))?,
        );
    }
    Ok(content_length)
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
            // POST /models carries a JSON body after the blank line. Read
            // exactly content-length more bytes when a body is declared.
            let want = parse_content_length(&buf)?.unwrap_or(0);
            if want > 0 {
                let header_end = buf.len();
                let Some(total) = header_end.checked_add(want) else {
                    bail!("IPC request too large");
                };
                if total > MAX_REQUEST_BYTES {
                    bail!("IPC request too large");
                }
                buf.resize(total, 0);
                tokio::time::timeout(REQUEST_TIMEOUT, reader.read_exact(&mut buf[header_end..]))
                    .await
                    .context("IPC body timed out")??;
            }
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
        assert_eq!(
            parse_request_line("GET /snapshot?limit=25 HTTP/1.1").unwrap(),
            IpcRequest::Snapshot { limit: 25 }
        );
    }

    #[test]
    fn defaults_and_clamps_limit() {
        assert_eq!(
            parse_request_line("GET /snapshot HTTP/1.1").unwrap(),
            IpcRequest::Snapshot {
                limit: DEFAULT_EVENT_LIMIT
            }
        );
        assert_eq!(
            parse_request_line("GET /snapshot?limit=999999 HTTP/1.1").unwrap(),
            IpcRequest::Snapshot {
                limit: MAX_EVENT_LIMIT
            }
        );
        assert_eq!(
            parse_request_line("GET /snapshot?limit=nope HTTP/1.1").unwrap(),
            IpcRequest::Snapshot {
                limit: DEFAULT_EVENT_LIMIT
            }
        );
    }

    #[test]
    fn parses_custom_summary_requests() {
        let request =
            parse_request_line("POST /summary?minutes=120&reason=after+deep%20work HTTP/1.1")
                .unwrap();
        assert_eq!(
            request,
            IpcRequest::Summary {
                minutes: 120,
                reason: "after deep work".to_string(),
            }
        );
        let default_reason = parse_request_line("POST /summary?minutes=15 HTTP/1.1").unwrap();
        assert_eq!(
            default_reason,
            IpcRequest::Summary {
                minutes: 15,
                reason: "custom".to_string(),
            }
        );
    }

    #[test]
    fn rejects_bad_methods_paths_and_summary_ranges() {
        assert!(parse_request_line("POST /snapshot HTTP/1.1").is_err());
        assert!(parse_request_line("GET /summary?minutes=30 HTTP/1.1").is_err());
        assert!(parse_request_line("GET /config HTTP/1.1").is_err());
        assert!(parse_request_line("POST /summary HTTP/1.1").is_err());
        assert!(parse_request_line("POST /summary?minutes=0 HTTP/1.1").is_err());
        assert!(parse_request_line("POST /summary?minutes=999999 HTTP/1.1").is_err());
        assert!(parse_request_line("POST /summary?minutes=abc HTTP/1.1").is_err());
    }

    #[test]
    fn query_components_roundtrip_and_bound_controls() {
        let raw = "after /tmp work? 100%\n";
        let encoded = encode_query_component(raw);
        assert!(!encoded.contains(' '));
        assert!(!encoded.contains('?'));
        let decoded = decode_query_component(&encoded);
        assert_eq!(decoded, raw);
        assert_eq!(decode_query_component("bad%2"), "bad%2");
        assert_eq!(decode_query_component("a+b"), "a b");
    }

    #[test]
    fn parses_content_length_from_complete_headers() {
        let headers = b"POST /models HTTP/1.1\r\nHost: hyprrecal\r\ncontent-length: 12\r\n\r\n";
        assert_eq!(parse_content_length(headers).unwrap(), Some(12));
        let none = b"GET /snapshot HTTP/1.1\r\n\r\n";
        assert_eq!(parse_content_length(none).unwrap(), None);
        let duplicate = b"POST /models HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\n";
        assert!(parse_content_length(duplicate).is_err());
        let invalid = b"POST /models HTTP/1.1\r\nContent-Length: nope\r\n\r\n";
        assert!(parse_content_length(invalid).is_err());
        // A body line that resembles Content-Length is not a header.
        let body_lookalike =
            b"POST /models HTTP/1.1\r\nContent-Length: 12\r\n\r\nContent-Length: 99\r\n";
        assert_eq!(parse_content_length(body_lookalike).unwrap(), Some(12));
        let body_only_field =
            b"POST /models HTTP/1.1\r\nHost: hyprrecal\r\n\r\nContent-Length: 99\r\n";
        assert_eq!(parse_content_length(body_only_field).unwrap(), None);
    }

    #[tokio::test]
    async fn reads_post_body_after_headers() {
        use tokio::io::AsyncWriteExt;
        let (mut client, mut server) = tokio::net::UnixStream::pair().unwrap();
        client
            .write_all(
                b"POST /models HTTP/1.1\r\nContent-Length: 31\r\n\r\n{\"action\":\"delete\",\"model\":\"x\"}",
            )
            .await
            .unwrap();
        let raw = read_request(&mut server).await.unwrap();
        assert!(
            raw.ends_with("{\"action\":\"delete\",\"model\":\"x\"}"),
            "{raw}"
        );
    }

    #[tokio::test]
    async fn rejects_short_post_body() {
        use tokio::io::AsyncWriteExt;
        let (mut client, mut server) = tokio::net::UnixStream::pair().unwrap();
        client
            .write_all(b"POST /models HTTP/1.1\r\nContent-Length: 10\r\n\r\nabc")
            .await
            .unwrap();
        client.shutdown().await.unwrap();
        assert!(read_request(&mut server).await.is_err());
    }

    #[tokio::test]
    async fn accepts_body_near_request_cap() {
        use tokio::io::AsyncWriteExt;
        let (mut client, mut server) = tokio::net::UnixStream::pair().unwrap();
        let body_len = MAX_REQUEST_BYTES - 128;
        let head = format!("POST /models HTTP/1.1\r\nContent-Length: {body_len}\r\n\r\n");
        assert!(head.len() + body_len <= MAX_REQUEST_BYTES);
        let body = vec![b'a'; body_len];
        client.write_all(head.as_bytes()).await.unwrap();
        client.write_all(&body).await.unwrap();
        let raw = read_request(&mut server).await.unwrap();
        assert_eq!(raw.len(), head.len() + body_len);
    }

    #[tokio::test]
    async fn rejects_body_that_exceeds_request_cap() {
        use tokio::io::AsyncWriteExt;
        let (mut client, mut server) = tokio::net::UnixStream::pair().unwrap();
        let head = format!(
            "POST /models HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_REQUEST_BYTES - 10
        );
        assert!(head.len() + (MAX_REQUEST_BYTES - 10) > MAX_REQUEST_BYTES);
        client.write_all(head.as_bytes()).await.unwrap();
        let err = read_request(&mut server).await.unwrap_err();
        assert!(err.to_string().contains("too large"), "got: {err:#}");
    }

    #[tokio::test]
    async fn handler_skips_model_actions_after_shutdown() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::TempDir::new().unwrap();
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let repo = Arc::new(crate::adapters::model_repository::FsModelRepository::new(
            dir.path().to_path_buf(),
        ));
        let manager = Arc::new(ModelManager::new(repo, store.clone(), clock.clone()));
        let (_cfg_tx, cfg_rx) = watch::channel(Config::default());
        let (_shutdown_tx, shutdown_rx) = watch::channel(true);
        let body = format!(
            "{{\"action\":\"download\",\"model\":\"{}\"}}",
            crate::daemon::models::DEFAULT_OCR_MODEL
        );
        let request = format!(
            "POST /models HTTP/1.1\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let (mut client, mut server) = tokio::net::UnixStream::pair().unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        handle_client(
            &mut server,
            &store,
            &cfg_rx,
            clock.as_ref(),
            None,
            Some(&manager),
            &shutdown_rx,
        )
        .await
        .unwrap();
        drop(server);
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        assert!(
            response.is_empty(),
            "handler must not dispatch after shutdown: {}",
            String::from_utf8_lossy(&response)
        );
        assert!(!manager.is_downloading().await);
    }

    #[tokio::test]
    async fn serve_stops_and_returns_on_shutdown() {
        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("ipc.sock");
        let (listener, _) = bind(&socket).unwrap();
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("ldb")).unwrap());
        let (_cfg_tx, cfg_rx) = watch::channel(Config::default());
        let clock: Arc<dyn Clock> = Arc::new(crate::adapters::runtime::FixedClock(0));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(serve(
            listener,
            store,
            cfg_rx,
            clock,
            None,
            None,
            shutdown_rx,
        ));
        let _client = tokio::net::UnixStream::connect(&socket).await.unwrap();
        // Let the accept loop hand the idle client to a handler.
        tokio::time::sleep(Duration::from_millis(50)).await;
        shutdown_tx.send(true).unwrap();
        let joined = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("serve did not stop on shutdown");
        joined.unwrap().unwrap();
    }
}
