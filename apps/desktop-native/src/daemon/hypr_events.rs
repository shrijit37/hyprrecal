//! Hyprland event-socket listener for smart capture triggers.
//!
//! Smart mode connects to Hyprland's `.socket2.sock` stream and wakes the
//! capture loop when the focused window, title, workspace or monitor layout
//! changes. The listener retries on disconnect. The pipeline still enforces
//! the configured cooldown and heartbeat, so a quiet compositor falls back to
//! periodic captures and an event burst cannot over-capture.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::UnixStream,
    sync::mpsc,
};
use tracing::debug;

use crate::daemon::focus;

const TRIGGER_EVENTS: &[&str] = &[
    "activewindow",
    "activewindowv2",
    "windowtitle",
    "windowtitlev2",
    "workspace",
    "workspacev2",
    "openwindow",
    "closewindow",
    "movewindow",
    "fullscreen",
    "monitoradded",
    "monitoraddedv2",
    "monitorremoved",
    "monitorremovedv2",
    "activelayout",
];

/// Whether a Hyprland event line should wake the capture loop.
pub fn event_relevant(line: &str) -> bool {
    let Some((name, _)) = line.split_once(">>") else {
        return false;
    };
    let name = name.trim();
    TRIGGER_EVENTS.contains(&name)
}

fn event_socket_for(command_socket: &Path) -> PathBuf {
    if command_socket
        .file_name()
        .is_some_and(|name| name == ".socket2.sock")
    {
        return command_socket.to_path_buf();
    }
    command_socket.with_file_name(".socket2.sock")
}

fn is_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(path)
        .map(|meta| meta.file_type().is_socket())
        .unwrap_or(false)
}

/// Live event-socket candidates in priority order, resolved from the
/// composition root's environment snapshot.
fn event_socket_candidates(env: &focus::SocketEnv, instance: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(override_path) = &env.socket_override {
        let candidate = event_socket_for(Path::new(override_path));
        if is_socket(&candidate) {
            out.push(candidate);
        }
        return out;
    }
    if let Ok(command_sockets) = focus::socket::candidates(env, instance) {
        for command_socket in command_sockets {
            let candidate = event_socket_for(&command_socket);
            if is_socket(&candidate) {
                out.push(candidate);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Listen for Hyprland events and forward wakeups. Runs until aborted.
pub async fn listen(env: focus::SocketEnv, instance: String, tx: mpsc::Sender<()>) {
    loop {
        let candidates = event_socket_candidates(&env, &instance);
        if candidates.is_empty() {
            debug!("no live Hyprland event socket; using smart heartbeat");
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        let mut connected = None;
        for candidate in candidates {
            match UnixStream::connect(&candidate).await {
                Ok(stream) => {
                    debug!(socket = %candidate.display(), "connected to Hyprland event socket");
                    connected = Some(stream);
                    break;
                }
                Err(error) => {
                    debug!(error = %error, socket = %candidate.display(), "Hyprland event socket connection failed");
                }
            }
        }
        let Some(stream) = connected else {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        };
        let mut lines = BufReader::new(stream).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    if event_relevant(&line) {
                        let _ = tx.try_send(());
                    }
                }
                Ok(None) => {
                    debug!("Hyprland event socket closed; reconnecting");
                    break;
                }
                Err(error) => {
                    debug!(error = %error, "Hyprland event socket read failed; reconnecting");
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relevant_window_and_workspace_events_wake_capture() {
        assert!(event_relevant("activewindow>>kitty,shell"));
        assert!(event_relevant("windowtitle>>firefox,Example"));
        assert!(event_relevant("workspace>>2"));
        assert!(event_relevant("monitorremoved>>DP-1"));
        assert!(event_relevant("fullscreen>>1"));
    }

    #[test]
    fn unrelated_and_malformed_events_are_ignored() {
        assert!(!event_relevant("keyboardlayout>>us"));
        assert!(!event_relevant("activewindow"));
        assert!(!event_relevant(""));
        assert!(!event_relevant(">>no-event-name"));
    }

    #[test]
    fn event_socket_is_sibling_of_command_socket() {
        let cmd = Path::new("/run/user/1000/hypr/abc/.socket.sock");
        assert_eq!(
            event_socket_for(cmd),
            PathBuf::from("/run/user/1000/hypr/abc/.socket2.sock")
        );
        let event = Path::new("/tmp/custom/.socket2.sock");
        assert_eq!(event_socket_for(event), event);
    }
}
