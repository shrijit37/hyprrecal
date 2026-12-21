//! Bounded client for the daemon's user-only Unix-socket IPC.
//!
//! The server lives in `adapters::ipc_server`. One shared client keeps the CLI and the
//! stdio MCP server from each re-implementing the HTTP framing and the size
//! and timeout bounds.

use anyhow::{Context, Result, bail};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

use crate::adapters::ipc_server;
use crate::daemon::config::Config;

/// One bounded IPC reply: the HTTP status code and the response body.
pub struct IpcReply {
    pub status: u16,
    pub body: String,
}

/// Send one HTTP request to the running daemon and read a bounded reply.
pub fn request(
    cfg: &Config,
    data_dir: &Path,
    request: &str,
    max_response_bytes: usize,
    timeout: Duration,
) -> Result<IpcReply> {
    let path = ipc_server::socket_path(cfg, data_dir);
    let mut stream = UnixStream::connect(&path)
        .with_context(|| format!("connecting to daemon IPC at {}", path.display()))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let read = stream.read(&mut buf)?;
        if read == 0 {
            break;
        }
        if raw.len().saturating_add(read) > max_response_bytes {
            bail!("daemon IPC response too large");
        }
        raw.extend_from_slice(&buf[..read]);
    }
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_ref(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    Ok(IpcReply {
        status,
        body: body.to_string(),
    })
}
