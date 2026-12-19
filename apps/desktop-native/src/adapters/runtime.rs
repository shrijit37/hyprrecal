//! Process-environment and system-clock adapters.

use anyhow::Result;
use directories::ProjectDirs;
use std::path::PathBuf;

use crate::daemon::ports::{Clock, Paths, SecretSource};

/// System wall clock. This is the only place the daemon core's clock is
/// resolved from the host.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    fn now_iso(&self) -> String {
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }
}

/// Secret lookup backed by the process environment.
#[derive(Debug, Default, Clone, Copy)]
pub struct EnvSecrets;

impl SecretSource for EnvSecrets {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|value| !value.is_empty())
    }
}

/// Resolve config and data paths from the environment one time at the
/// composition root.
pub fn paths_from_env() -> Paths {
    let config_path = match std::env::var("HYPRRECAL_CONFIG") {
        Ok(path) => PathBuf::from(path),
        Err(_) => ProjectDirs::from("dev", "hyprrecal", "hyprrecal")
            .map(|dirs| dirs.config_dir().join("config.json"))
            .unwrap_or_else(|| PathBuf::from("config.json")),
    };
    let data_dir = match std::env::var("HYPRRECAL_DATA_DIR") {
        Ok(path) => PathBuf::from(path),
        Err(_) => ProjectDirs::from("dev", "hyprrecal", "hyprrecal")
            .map(|dirs| dirs.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("data")),
    };
    Paths {
        data_dir,
        config_path,
    }
}

/// Shared HTTP client builder used by the outbound adapter modules.
pub fn http_client(timeout_ms: u64) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout_ms.max(1_000)))
        .pool_max_idle_per_host(2)
        .build()?)
}

/// Deterministic clock for tests. Dates are fixed at the Unix epoch unless
/// advanced; `now_iso` stays RFC 3339 with millisecond precision like the
/// system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct FixedClock(pub i64);

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0
    }

    fn now_iso(&self) -> String {
        chrono::DateTime::from_timestamp_millis(self.0)
            .unwrap_or(chrono::DateTime::UNIX_EPOCH)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }
}

/// In-memory secrets for tests.
#[derive(Debug, Default, Clone)]
pub struct MapSecrets(pub std::collections::HashMap<String, String>);

impl SecretSource for MapSecrets {
    fn get(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}
