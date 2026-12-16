//! Raw, read-only daemon data for the GUI's "show what we have" pages.
//!
//! Unlike `dashboard_snapshot`, this does not aggregate or summarise anything:
//! it returns the daemon's config and its bounded in-memory log tail verbatim so
//! the desktop pages can render the actual records. Config secrets are redacted
//! and the log tail stays bounded. No writes, no network calls, no fabrication.

use chrono::Local;
use hyprrecal_daemon::{config::Config, ipc::socket_path, query::query_logs_tail};
use serde::Serialize;
use serde_json::Value;

const EVENT_LIMIT: usize = 2_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSnapshot {
    pub generated_at: String,
    /// Where the records came from: the live daemon socket or the on-disk log.
    pub source: String,
    pub pid: Option<i32>,
    /// Config with secret values redacted (only env var *names* remain).
    pub config: Value,
    /// Raw log envelopes: `{ seq, timestamp, event_type, payload }`.
    pub events: Vec<Value>,
    pub notice: Option<String>,
}

/// The GUI's read-only path to the raw records. Never fabricates data: when the
/// socket and the log are both unavailable it returns an empty tail plus a
/// notice that says why.
#[tauri::command]
pub fn raw_snapshot() -> RawSnapshot {
    let config_path = Config::default_path();
    let local_config = Config::load(&config_path).ok();
    let config = local_config.clone().unwrap_or_default();

    let socket = socket_path(&config);
    let live = if socket.exists() {
        crate::ipc::fetch(&socket).ok()
    } else {
        None
    };

    let (config, pid, events, source, notice) = match live {
        Some(snapshot) => (
            snapshot.config,
            Some(snapshot.pid).filter(|pid| *pid > 0),
            snapshot.events,
            "daemon-socket",
            None,
        ),
        None => {
            let (config, config_notice) = match local_config {
                Some(cfg) => (cfg, None),
                None => (
                    Config::default(),
                    Some("Config could not be read; showing defaults.".to_string()),
                ),
            };
            let db_path = config
                .daemon
                .db_path
                .clone()
                .unwrap_or_else(|| Config::data_dir().join("leveldb"));
            // `query_logs` returns the *oldest* matches up to the limit; the
            // live path serves the newest tail. Use the tail query here too so
            // both sources show the same slice when the daemon is stopped.
            let events = if db_path.join("CURRENT").exists() {
                query_logs_tail(&db_path, None, EVENT_LIMIT).ok()
            } else {
                None
            };
            let notice = config_notice.or_else(|| match &events {
                Some(_) => None,
                None => Some(
                    "The daemon socket is unavailable and the log could not be read.".to_string(),
                ),
            });
            (config, None, events.unwrap_or_default(), "log-file", notice)
        }
    };

    RawSnapshot {
        generated_at: Local::now().to_rfc3339(),
        source: source.to_string(),
        pid,
        config: redact_config(&config),
        events,
        notice,
    }
}

/// The config is shown raw for debugging, but a configured database URI can
/// carry credentials. Replace it with a marker; keep the env var *name* so the
/// UI can still explain where the secret comes from.
fn redact_config(config: &Config) -> Value {
    let mut value = match serde_json::to_value(config) {
        Ok(value) => value,
        Err(_) => return Value::Null,
    };
    if let Some(database) = value.get_mut("database").and_then(Value::as_object_mut) {
        let has_secret = database
            .get("uri")
            .and_then(Value::as_str)
            .is_some_and(|uri| !uri.is_empty());
        if has_secret {
            database.insert("uri".to_string(), Value::String("[redacted]".to_string()));
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_a_configured_database_uri() {
        let mut config = Config::default();
        config.database.uri = "postgres://user:password@localhost/db".to_string();
        let value = redact_config(&config);
        assert_eq!(value["database"]["uri"], json!("[redacted]"));
        assert_eq!(value["database"]["uri_env"], json!("DATABASE_URL"));
    }

    #[test]
    fn leaves_an_empty_database_uri_untouched() {
        let value = redact_config(&Config::default());
        assert_eq!(value["database"]["uri"], json!(""));
    }

    #[test]
    fn keeps_api_key_env_names_visible() {
        let value = redact_config(&Config::default());
        assert_eq!(value["ocr"]["api_key_env"], json!("HYPRRECAL_OCR_API_KEY"));
    }

    #[test]
    fn command_payload_uses_the_keys_the_frontend_reads() {
        let snapshot = raw_snapshot();
        let value = serde_json::to_value(&snapshot).unwrap();
        for key in ["generatedAt", "source", "pid", "config", "events", "notice"] {
            assert!(value.get(key).is_some(), "missing camelCase key {key}");
        }
        assert!(value["config"].is_object());
        assert!(value["events"].is_array());
        assert!(!snapshot.source.is_empty());
    }
}
