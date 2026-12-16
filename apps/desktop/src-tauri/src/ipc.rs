//! Minimal read-only client for the daemon's local snapshot endpoint.
//!
//! Kept intentionally tiny: one GET, one bounded response, no retries. The
//! dashboard polls, so a failed request is simply retried on the next tick.

use anyhow::{Context, Result, bail};
use hyprrecal_daemon::config::Config;
use serde::Deserialize;
use serde_json::Value;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_millis(1_500);

#[derive(Debug, Deserialize)]
pub struct LiveSnapshot {
    pub pid: i32,
    pub config: Config,
    pub events: Vec<Value>,
}

pub fn fetch(path: &Path, limit: usize) -> Result<LiveSnapshot> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let request = format!(
        "GET /snapshot?limit={limit} HTTP/1.1\r\nHost: hyprrecal\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.take(MAX_RESPONSE_BYTES).read_to_end(&mut raw)?;
    let (head, body) = split_response(&raw)?;
    if !head.starts_with(b"HTTP/1.1 200") {
        bail!("daemon IPC returned an error");
    }
    serde_json::from_slice(body).context("invalid daemon IPC response")
}

fn split_response(raw: &[u8]) -> Result<(&[u8], &[u8])> {
    let marker = b"\r\n\r\n";
    let at = raw
        .windows(marker.len())
        .position(|window| window == marker)
        .context("malformed daemon IPC response")?;
    Ok((&raw[..at], &raw[at + marker.len()..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_http_response() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        let (head, body) = split_response(raw).unwrap();
        assert!(head.starts_with(b"HTTP/1.1 200"));
        assert_eq!(body, b"{}");
    }

    #[test]
    fn rejects_response_without_header_end() {
        assert!(split_response(b"HTTP/1.1 200 OK\r\n").is_err());
    }

    #[test]
    fn parses_live_snapshot_shape() {
        // Minimal shape returned by the daemon: config defaults are allowed.
        let raw = br#"{"pid":1234,"config":{},"events":[{"event_type":"daemon_start","timestamp":"2026-12-15T00:00:00Z"}]}"#;
        let snapshot: LiveSnapshot = serde_json::from_slice(raw).unwrap();
        assert_eq!(snapshot.pid, 1234);
        assert_eq!(snapshot.events.len(), 1);
        assert_eq!(snapshot.config.capture.interval_secs, 90);
    }
}
