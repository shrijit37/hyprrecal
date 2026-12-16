//! Read/write the daemon config from the desktop app.
//!
//! The GUI edits the same `config.json` the daemon reads. Writes validate the
//! full document before saving, preserve redacted secrets, and best-effort
//! signal a running daemon to reload.

use hyprrecal_daemon::config::Config;
use serde::Deserialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn config_path() -> PathBuf {
    Config::default_path()
}

fn redact_config_value(config: &Config) -> Value {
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

/// Load the on-disk config, defaulting only when the file is genuinely absent.
/// An existing but unreadable or malformed file must be an error: showing
/// defaults for it would let the next Save silently replace the user's file.
fn load_config(path: &Path) -> Result<Config, String> {
    match std::fs::metadata(path) {
        Ok(_) => Config::load(path).map_err(|e| format!("could not read config: {e}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(format!("could not read config: {error}")),
    }
}

/// Returns the config document the GUI should edit. Secret values are redacted;
/// only env var names remain. Missing config falls back to defaults.
#[tauri::command]
pub fn get_config() -> Result<Value, String> {
    get_config_at(&config_path())
}

fn get_config_at(path: &Path) -> Result<Value, String> {
    Ok(redact_config_value(&load_config(path)?))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveConfigInput {
    pub config: Value,
}

/// Validate and save a full config document, then ask the daemon to reload.
/// Redacted secret sentinels are preserved from the existing on-disk config.
#[tauri::command]
pub fn save_config(input: SaveConfigInput) -> Result<Value, String> {
    save_config_at(input, &config_path(), &Config::data_dir())
}

/// The work of `save_config`, with paths passed in so it can be tested without
/// touching global environment or the user's real config.
fn save_config_at(input: SaveConfigInput, path: &Path, data_dir: &Path) -> Result<Value, String> {
    let existing = load_config(path)?;
    let mut incoming = input.config;

    // Preserve secrets that were redacted for display.
    if let (Some(db), Some(existing_db)) = (
        incoming.get_mut("database").and_then(Value::as_object_mut),
        serde_json::to_value(&existing)
            .ok()
            .and_then(|v| v.get("database").cloned())
            .and_then(|v| v.as_object().cloned()),
    ) {
        let uri = db.get("uri").and_then(Value::as_str).unwrap_or("");
        if (uri.is_empty() || uri == "[redacted]")
            && let Some(old) = existing_db.get("uri")
        {
            db.insert("uri".to_string(), old.clone());
        }
    }

    let mut config: Config =
        serde_json::from_value(incoming).map_err(|e| format!("invalid config: {e}"))?;
    // Keep version stable.
    if config.version == 0 {
        config.version = existing.version;
    }
    config
        .validate()
        .map_err(|e| format!("invalid config: {e}"))?;
    config
        .save(path)
        .map_err(|e| format!("could not save config: {e}"))?;

    // Best-effort reload signal; daemon may not be running.
    let _ = signal_daemon_reload(data_dir);

    Ok(redact_config_value(&config))
}

/// A pid from a mutable file is only trusted once we have checked it names our
/// daemon, so a replaced or stale file cannot deliver SIGUSR2 to a bystander.
#[cfg(target_os = "linux")]
fn verify_daemon_pid(pid: i32) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline"))
        .map_err(|e| format!("cannot verify daemon: {e}"))?;
    let argv0 = cmdline.split(|b| *b == 0).next().unwrap_or_default();
    let name = Path::new(OsStr::from_bytes(argv0))
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if name != "hyprrecal-daemon" {
        return Err("daemon.pid does not name hyprrecal-daemon".to_string());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn verify_daemon_pid(_pid: i32) -> Result<(), String> {
    Err("daemon reload signal requires Linux process verification".to_string())
}

/// Signal the daemon to reload, with no reliance on a check-then-kill window.
/// A pidfd pins the exact process we verified; sending through it cannot be
/// redirected by PID reuse between a liveness check and the signal.
fn signal_daemon_reload(data_dir: &Path) -> Result<(), String> {
    let pid_path = data_dir.join("daemon.pid");

    // Never follow a planted symlink or trust a file other users can write.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta =
            std::fs::symlink_metadata(&pid_path).map_err(|e| format!("no daemon pid: {e}"))?;
        if !meta.file_type().is_file() || meta.mode() & 0o022 != 0 {
            return Err("unsafe daemon pid file".to_string());
        }
    }

    let pid = std::fs::read_to_string(&pid_path)
        .map_err(|e| format!("no daemon pid: {e}"))?
        .trim()
        .parse::<i32>()
        .map_err(|e| format!("bad pid: {e}"))?;
    if pid <= 0 {
        return Err("invalid pid".to_string());
    }

    #[cfg(target_os = "linux")]
    {
        // SAFETY: pidfd_open returns a new fd for pid, or -1; no memory is written.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if fd < 0 {
            return Err(format!(
                "daemon not running: {}",
                std::io::Error::last_os_error()
            ));
        }
        let fd = fd as libc::c_int;
        // Verify while the pidfd holds the process, so the pid cannot be reused,
        // and never signal a process we have not identified as the daemon.
        if let Err(error) = verify_daemon_pid(pid) {
            // SAFETY: fd was returned by pidfd_open and has not been closed yet.
            unsafe { libc::close(fd) };
            return Err(error);
        }
        // SAFETY: fd is an open pidfd, and a null siginfo asks for default delivery.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd,
                libc::SIGUSR2,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        let failed = (rc != 0).then(std::io::Error::last_os_error);
        // SAFETY: fd was returned by pidfd_open and has not been closed yet.
        unsafe { libc::close(fd) };
        if let Some(error) = failed {
            return Err(format!("could not signal daemon: {error}"));
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    {
        verify_daemon_pid(pid)?;
        // SAFETY: kill with SIGUSR2 only reaches a process we just verified.
        let rc = unsafe { libc::kill(pid, libc::SIGUSR2) };
        if rc != 0 {
            return Err(format!(
                "could not signal daemon: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_a_full_gui_config() {
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-config-test-{}", std::process::id()));
        let path = dir.join("config.json");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::default();
        cfg.gui_settings.timeline_days = 10;
        cfg.gui_settings.start_on_login = true;
        let value = serde_json::to_value(&cfg).unwrap();
        let saved = save_config_at(SaveConfigInput { config: value }, &path, &dir).unwrap();
        assert_eq!(saved["gui_settings"]["timeline_days"], json!(10));
        let on_disk = Config::load(&path).unwrap();
        assert_eq!(on_disk.gui_settings.timeline_days, 10);
        assert!(on_disk.gui_settings.start_on_login);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keeps_a_redacted_database_uri() {
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-redact-test-{}", std::process::id()));
        let path = dir.join("config.json");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut existing = Config::default();
        existing.database.uri = "postgres://user:secret@localhost/db".to_string();
        existing.save(&path).unwrap();

        let mut incoming = serde_json::to_value(Config::default()).unwrap();
        incoming["database"]["uri"] = json!("[redacted]");
        let saved = save_config_at(SaveConfigInput { config: incoming }, &path, &dir).unwrap();
        assert_eq!(saved["database"]["uri"], json!("[redacted]"));

        let on_disk = Config::load(&path).unwrap();
        assert_eq!(on_disk.database.uri, "postgres://user:secret@localhost/db");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn never_overwrites_an_unreadable_config() {
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-unreadable-test-{}", std::process::id()));
        let path = dir.join("config.json");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"{ not json").unwrap();

        assert!(get_config_at(&path).is_err());
        let incoming = serde_json::to_value(Config::default()).unwrap();
        let result = save_config_at(SaveConfigInput { config: incoming }, &path, &dir);
        assert!(result.is_err());
        // The corrupt file is left intact so the user can recover their settings.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlinked_daemon_pid_file() {
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-pid-symlink-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("real.pid"), b"1").unwrap();
        std::os::unix::fs::symlink("real.pid", dir.join("daemon.pid")).unwrap();
        assert!(signal_daemon_reload(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defaults_only_when_the_config_file_is_absent() {
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-absent-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        assert!(!path.exists());
        assert!(get_config_at(&path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
