use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use hyprrecal_daemon::{config::Config, query::query_logs_tail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{Read, Write},
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::Path,
    time::Duration,
};

const RECENT_WINDOW_SEC: i64 = 2 * 60 * 60;
const EVENT_LIMIT: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthLevel {
    Ok,
    Degraded,
    Error,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentHealth {
    pub id: String,
    pub label: String,
    pub level: HealthLevel,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonHealth {
    pub daemon_running: bool,
    pub pid: Option<i32>,
    pub components: Vec<ComponentHealth>,
    pub checked_at: String,
}

/// Fresh synchronous liveness probe used before destructive local-log
/// deletion. It deliberately ignores any cached UI health resource and fails
/// closed if liveness cannot be determined, so an unknown or stale state can
/// never authorize removing a live daemon's LevelDB directory.
pub fn probe_daemon_running() -> Result<bool> {
    let config_path = Config::default_path();
    let config = if config_path.exists() {
        Config::load(&config_path).context("loading config for daemon liveness probe")?
    } else {
        Config::default()
    };
    probe_daemon_running_at(
        &Config::data_dir(),
        &hyprrecal_daemon::ipc::socket_path(&config),
    )
}

fn probe_daemon_running_at(data_dir: &Path, socket_path: &Path) -> Result<bool> {
    // A socket that accepts a request and answers is a live daemon, even if
    // its pid file was replaced or removed.
    match std::fs::symlink_metadata(socket_path) {
        Ok(_) => match UnixStream::connect(socket_path) {
            Ok(mut stream) => {
                stream
                    .set_read_timeout(Some(Duration::from_millis(1_000)))
                    .context("setting IPC probe read timeout")?;
                stream
                    .set_write_timeout(Some(Duration::from_millis(1_000)))
                    .context("setting IPC probe write timeout")?;
                stream
                    .write_all(
                        b"GET /snapshot?limit=1 HTTP/1.1\r\nHost: hyprrecal\r\nConnection: close\r\n\r\n",
                    )
                    .context("probing daemon IPC socket")?;
                let mut reply = [0u8; 32];
                let read = stream
                    .read(&mut reply)
                    .context("waiting for daemon IPC probe reply")?;
                if read == 0 {
                    bail!("daemon IPC socket closed without a reply");
                }
                return Ok(true);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                ) =>
            {
                // Stale socket from a stopped/crashed daemon: fall through to
                // the pid file instead of trusting the stale filesystem entry.
            }
            Err(error) => return Err(error).context("probing daemon IPC socket"),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("checking daemon IPC socket"),
    }

    let pid_path = data_dir.join("daemon.pid");
    let meta = match std::fs::symlink_metadata(&pid_path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("checking daemon pid file"),
    };
    if !meta.file_type().is_file() {
        bail!("cannot determine daemon liveness: pid file is not a regular file");
    }
    if meta.mode() & 0o022 != 0 {
        bail!("cannot determine daemon liveness: pid file is group/world writable");
    }
    // SAFETY: geteuid takes no pointers and has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } {
        bail!("cannot determine daemon liveness: pid file is owned by another user");
    }
    let raw = std::fs::read_to_string(&pid_path).context("reading daemon pid file")?;
    let pid: i32 = raw
        .trim()
        .parse()
        .context("cannot determine daemon liveness: invalid daemon pid")?;
    if pid <= 0 {
        bail!("cannot determine daemon liveness: invalid daemon pid");
    }
    // SAFETY: kill(pid, 0) performs only an existence/permission check.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        // EPERM means the process exists but belongs to another user; treat
        // it as live rather than risking deletion under a running daemon.
        Some(libc::EPERM) => Ok(true),
        _ => Err(error).context(format!("cannot determine liveness of daemon pid {pid}")),
    }
}

pub fn load_health() -> Result<DaemonHealth> {
    let config_path = Config::default_path();
    let config = if config_path.exists() {
        Config::load(&config_path).unwrap_or_default()
    } else {
        Config::default()
    };
    let pid = daemon_pid();
    let running = pid.is_some();
    // When the daemon is live, its IPC snapshot is the only safe way to read
    // the event tail (it owns the LevelDB lock). Fall back to the on-disk log
    // when the socket is unavailable or the daemon is stopped.
    let events = if running {
        match crate::backend::snapshot::load_snapshot() {
            Ok(snapshot) => snapshot.events,
            Err(_) => disk_events(&config),
        }
    } else {
        disk_events(&config)
    };
    Ok(compute_health(running, pid, &events))
}

fn daemon_pid() -> Option<i32> {
    let raw = std::fs::read_to_string(Config::data_dir().join("daemon.pid")).ok()?;
    let pid: i32 = raw.trim().parse().ok()?;
    if pid <= 0 {
        return None;
    }
    (unsafe { libc::kill(pid, 0) } == 0).then_some(pid)
}

fn disk_events(config: &Config) -> Vec<Value> {
    let path = config
        .daemon
        .db_path
        .clone()
        .unwrap_or_else(|| Config::data_dir().join("leveldb"));
    if !path.join("CURRENT").exists() {
        return Vec::new();
    }
    query_logs_tail(&path, None, EVENT_LIMIT).unwrap_or_default()
}

fn event_kind(event: &Value) -> &str {
    event
        .get("event_type")
        .or_else(|| event.get("eventType"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn compute_health(running: bool, pid: Option<i32>, events: &[Value]) -> DaemonHealth {
    let checked_at = Utc::now().to_rfc3339();
    let mut components = Vec::new();
    if !running {
        components.push(ComponentHealth {
            id: "daemon".into(),
            label: "Daemon process".into(),
            level: HealthLevel::Error,
            detail: Some("Daemon is not running".into()),
        });
        for (id, label) in [
            ("capture", "Capture"),
            ("focus", "Focus inference"),
            ("ocr", "OCR"),
            ("embedding", "Embeddings"),
            ("database", "Database"),
            ("work_queue", "Work queue"),
        ] {
            components.push(ComponentHealth {
                id: id.into(),
                label: label.into(),
                level: HealthLevel::Unknown,
                detail: Some("Daemon is not running".into()),
            });
        }
        return DaemonHealth {
            daemon_running: false,
            pid,
            components,
            checked_at,
        };
    }
    components.push(ComponentHealth {
        id: "daemon".into(),
        label: "Daemon process".into(),
        level: HealthLevel::Ok,
        detail: pid.map(|p| format!("pid {p}")),
    });

    let now = Utc::now().timestamp_millis();
    let window_ms = RECENT_WINDOW_SEC * 1000;
    let recent: Vec<&Value> = events
        .iter()
        .filter(|e| {
            e.get("timestamp")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .is_some_and(|dt| {
                    let age = now - dt.timestamp_millis();
                    age >= 0 && age <= window_ms
                })
        })
        .collect();
    let has = |k: &str| recent.iter().any(|e| event_kind(e) == k);
    let count = |k: &str| recent.iter().filter(|e| event_kind(e) == k).count();

    let capture_ok = recent.iter().any(|e| {
        event_kind(e) == "capture_run"
            && e.get("payload")
                .and_then(|p| p.get("status"))
                .and_then(Value::as_str)
                == Some("changed")
    });
    components.push(if capture_ok {
        ComponentHealth {
            id: "capture".into(),
            label: "Capture".into(),
            level: HealthLevel::Ok,
            detail: None,
        }
    } else if has("daemon_error") {
        ComponentHealth {
            id: "capture".into(),
            label: "Capture".into(),
            level: HealthLevel::Error,
            detail: Some("Recent daemon errors".into()),
        }
    } else {
        ComponentHealth {
            id: "capture".into(),
            label: "Capture".into(),
            level: HealthLevel::Unknown,
            detail: Some("No recent capture runs".into()),
        }
    });

    let focus_unavail = count("focus_unavailable");
    let focus_obs = count("focus_observation");
    components.push(if focus_obs > 0 && focus_unavail == 0 {
        ComponentHealth {
            id: "focus".into(),
            label: "Focus inference".into(),
            level: HealthLevel::Ok,
            detail: None,
        }
    } else if focus_unavail > 0 {
        ComponentHealth {
            id: "focus".into(),
            label: "Focus inference".into(),
            level: HealthLevel::Degraded,
            detail: Some("Focus unavailable recently".into()),
        }
    } else {
        ComponentHealth {
            id: "focus".into(),
            label: "Focus inference".into(),
            level: HealthLevel::Unknown,
            detail: Some("No recent focus observations".into()),
        }
    });

    components.push(simple_signal(
        &recent,
        "ocr",
        "OCR",
        "ocr_result",
        "ocr_error",
    ));
    components.push(simple_signal(
        &recent,
        "embedding",
        "Embeddings",
        "embedding",
        "embedding_error",
    ));
    components.push(simple_signal(
        &recent,
        "database",
        "Database",
        "postgres_write",
        "postgres_error",
    ));
    let dropped = count("work_dropped");
    components.push(if dropped > 0 {
        ComponentHealth {
            id: "work_queue".into(),
            label: "Work queue".into(),
            level: HealthLevel::Degraded,
            detail: Some(format!("{dropped} dropped jobs recently")),
        }
    } else {
        ComponentHealth {
            id: "work_queue".into(),
            label: "Work queue".into(),
            level: HealthLevel::Ok,
            detail: None,
        }
    });

    DaemonHealth {
        daemon_running: running,
        pid,
        components,
        checked_at,
    }
}

fn simple_signal(
    recent: &[&Value],
    id: &str,
    label: &str,
    ok_kind: &str,
    err_kind: &str,
) -> ComponentHealth {
    let err = recent.iter().filter(|e| event_kind(e) == err_kind).count();
    let ok = recent.iter().any(|e| event_kind(e) == ok_kind);
    if err > 0 && !ok {
        ComponentHealth {
            id: id.into(),
            label: label.into(),
            level: HealthLevel::Error,
            detail: Some(format!("Recent {err_kind} events")),
        }
    } else if ok {
        ComponentHealth {
            id: id.into(),
            label: label.into(),
            level: if err > 0 {
                HealthLevel::Degraded
            } else {
                HealthLevel::Ok
            },
            detail: if err > 0 {
                Some("Some recent errors".into())
            } else {
                None
            },
        }
    } else {
        ComponentHealth {
            id: id.into(),
            label: label.into(),
            level: HealthLevel::Unknown,
            detail: Some("No recent data".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_probe_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hyprrecal-health-probe-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_private(path: &std::path::Path, contents: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, contents).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn liveness_probe_reports_stopped_without_pid_or_socket() {
        let dir = temp_probe_dir("stopped");
        let running = probe_daemon_running_at(&dir, &dir.join("ipc.sock")).unwrap();
        assert!(!running);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn liveness_probe_reports_live_pid() {
        let dir = temp_probe_dir("live-pid");
        write_private(&dir.join("daemon.pid"), &std::process::id().to_string());
        let running = probe_daemon_running_at(&dir, &dir.join("ipc.sock")).unwrap();
        assert!(running);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn liveness_probe_fails_closed_on_unknown_or_unsafe_state() {
        let dir = temp_probe_dir("unknown");
        let socket = dir.join("ipc.sock");

        write_private(&dir.join("daemon.pid"), "not-a-pid");
        assert!(probe_daemon_running_at(&dir, &socket).is_err());

        std::fs::remove_file(dir.join("daemon.pid")).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", dir.join("daemon.pid")).unwrap();
        assert!(probe_daemon_running_at(&dir, &socket).is_err());

        let _ = std::fs::remove_file(dir.join("daemon.pid"));
        std::fs::write(dir.join("daemon.pid"), std::process::id().to_string()).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            dir.join("daemon.pid"),
            std::fs::Permissions::from_mode(0o666),
        )
        .unwrap();
        assert!(probe_daemon_running_at(&dir, &socket).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn liveness_probe_checks_live_socket_and_ignores_stale_one() {
        let dir = temp_probe_dir("socket");
        let socket = dir.join("ipc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 256];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        });
        assert!(probe_daemon_running_at(&dir, &socket).unwrap());
        server.join().unwrap();

        // Dropping the listener leaves the socket path behind; connect must
        // be refused and the probe must fall back to the pid file (absent
        // here), not treat the stale socket as a live daemon.
        assert!(!probe_daemon_running_at(&dir, &socket).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn running_daemon_health_uses_recent_events() {
        let now = Utc::now().to_rfc3339();
        let events = vec![
            json!({
                "event_type": "capture_run",
                "timestamp": now,
                "payload": { "id": "run-1", "status": "changed" },
            }),
            json!({ "event_type": "focus_observation", "timestamp": now }),
            json!({ "event_type": "ocr_result", "timestamp": now }),
            json!({ "event_type": "embedding", "timestamp": now }),
            json!({ "event_type": "postgres_write", "timestamp": now }),
        ];
        let health = compute_health(true, Some(42), &events);
        assert!(health.daemon_running);
        assert_eq!(health.pid, Some(42));
        for component in &health.components {
            assert_ne!(
                component.level,
                HealthLevel::Unknown,
                "{} stayed unknown with recent events",
                component.id
            );
        }
    }
}
