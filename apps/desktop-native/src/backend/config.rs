//! Structured config draft loading/saving for the Settings form.
//!
//! The form edits a JSON value tree bound to native controls. Saving
//! validates through `Config` before writing `config.json`, preserves a
//! redacted database URI (when the field was not replaced), sanitizes empty
//! list rows and asks a running daemon to reload. The embedded daemon reloads
//! in-process; an external daemon receives SIGUSR2.

use crate::daemon::config::Config;
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn config_path() -> PathBuf {
    crate::adapters::runtime::paths_from_env().config_path
}

/// Data-directory and config-file paths shown in Privacy / Data. The
/// environment is resolved behind the backend facade.
pub fn local_paths() -> (String, String) {
    let paths = crate::adapters::runtime::paths_from_env();
    (
        paths.data_dir.display().to_string(),
        paths.config_path.display().to_string(),
    )
}

pub fn load_config_value() -> Result<Value> {
    load_config_value_at(&config_path())
}

pub fn load_config_value_at(path: &Path) -> Result<Value> {
    let metadata = crate::adapters::metadata::FileModelMetadata::new(
        crate::adapters::runtime::paths_from_env().data_dir,
    );
    let cfg = if path.exists() {
        crate::adapters::config_store::load(path, &metadata)?
    } else {
        Config::default()
    };
    let mut value = serde_json::to_value(&cfg)?;
    redact(&mut value);
    Ok(value)
}

/// Outcome of saving settings: the config write succeeded, while signaling
/// a running daemon to reload may have failed and is surfaced separately.
#[derive(Debug)]
pub struct SaveOutcome {
    pub saved: Value,
    pub reload_error: Option<String>,
}

pub fn save_config_value(draft: &Value) -> Result<SaveOutcome> {
    let saved = save_config_value_at(&config_path(), draft)?;
    let reload_error = signal_reload().err().map(|e| format!("{e:#}"));
    Ok(SaveOutcome {
        saved,
        reload_error,
    })
}

pub fn save_config_value_at(path: &Path, draft: &Value) -> Result<Value> {
    let metadata = crate::adapters::metadata::FileModelMetadata::new(
        crate::adapters::runtime::paths_from_env().data_dir,
    );
    let existing = if path.exists() {
        Some(
            crate::adapters::config_store::load(path, &metadata)
                .context("reading the existing config before save")?,
        )
    } else {
        None
    };
    let mut incoming = sanitize(draft.clone());
    preserve_redacted_secret(&mut incoming, existing.as_ref());
    crate::daemon::config::preserve_legacy_providers(&mut incoming);
    let mut cfg: Config = serde_json::from_value(incoming).context("invalid config")?;
    cfg.normalize_providers();
    cfg.normalize_local_model_ids();
    if cfg.version == 0 {
        cfg.version = existing
            .as_ref()
            .map(|e| e.version)
            .unwrap_or(crate::daemon::config::CONFIG_VERSION);
    }
    cfg.validate_with(&metadata).context("invalid config")?;
    crate::adapters::config_store::save(&cfg, path).context("could not save config")?;
    let mut out = serde_json::to_value(&cfg)?;
    redact(&mut out);
    Ok(out)
}

fn redact(value: &mut Value) {
    if let Some(db) = value.get_mut("database").and_then(Value::as_object_mut) {
        let has = db
            .get("uri")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty() && s != "[redacted]");
        if has {
            db.insert("uri".into(), Value::String("[redacted]".into()));
        }
    }
}

fn preserve_redacted_secret(incoming: &mut Value, existing: Option<&Config>) {
    let Some(db) = incoming.get_mut("database").and_then(Value::as_object_mut) else {
        return;
    };
    let uri = db.get("uri").and_then(Value::as_str).unwrap_or("");
    if uri.is_empty() || uri == "[redacted]" {
        let replacement = existing
            .map(|c| c.database.uri.clone())
            .filter(|uri| !uri.is_empty());
        match replacement {
            Some(uri) => {
                db.insert("uri".into(), Value::String(uri));
            }
            None => {
                db.remove("uri");
            }
        }
    }
}

fn non_empty_strings(value: Option<&mut Value>) -> Option<()> {
    let arr = value?.as_array_mut()?;
    arr.retain(|item| item.as_str().is_some_and(|s| !s.trim().is_empty()));
    for item in arr.iter_mut() {
        if let Some(s) = item.as_str() {
            *item = Value::String(s.trim().to_string());
        }
    }
    Some(())
}

fn filter_array(value: Option<&mut Value>, keep: impl Fn(&Value) -> bool) -> Option<()> {
    let arr = value?.as_array_mut()?;
    arr.retain(keep);
    Some(())
}

fn has_text(value: &Value, key: &str) -> bool {
    value
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn rule_is_meaningful(rule: &Value) -> bool {
    has_text(rule, "id")
        || has_text(rule, "reason")
        || has_text(rule, "class_regex")
        || has_text(rule, "title_regex")
        || rule.get("workspace").and_then(Value::as_i64).is_some()
}

fn server_is_meaningful(server: &Value) -> bool {
    has_text(server, "name") || has_text(server, "url")
}

/// Remove blank rows the form may have added, so list editors behave like
/// immediate chips without requiring a separate "commit" step.
pub fn sanitize(mut draft: Value) -> Value {
    if let Some(privacy) = draft.get_mut("privacy") {
        non_empty_strings(privacy.get_mut("skip_title_patterns"));
        non_empty_strings(privacy.get_mut("skip_class_patterns"));
        filter_array(privacy.get_mut("extra_skip_rules"), rule_is_meaningful);
        filter_array(privacy.get_mut("allow_rules"), rule_is_meaningful);
    }
    if let Some(chat) = draft.get_mut("chat") {
        non_empty_strings(chat.get_mut("allowed_tools"));
    }
    if let Some(tracking) = draft.get_mut("project_tracking") {
        filter_array(tracking.get_mut("predefined_rules"), rule_is_meaningful);
    }
    if let Some(gui) = draft.get_mut("gui_settings")
        && let Some(arr) = gui
            .get_mut("capture_interval_quick_presets")
            .and_then(Value::as_array_mut)
    {
        arr.retain(|v| v.as_u64().is_some_and(|n| n > 0));
    }
    if let Some(mcp) = draft.get_mut("mcp") {
        filter_array(mcp.get_mut("servers"), server_is_meaningful);
    }
    draft
}

fn signal_reload() -> Result<()> {
    crate::adapters::process::signal_reload(&crate::adapters::runtime::paths_from_env().data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hyprrecal-config-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn roundtrip_redacts_database_uri_and_preserves_it_on_save() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("config.json");
        let mut initial = Config::default();
        initial.database.uri = "postgres://user:secret@localhost/hyprrecal".into();
        initial.chat.allowed_tools = vec!["read_note".into(), "  ".into()];
        crate::adapters::config_store::save(&initial, &path).unwrap();

        let loaded = load_config_value_at(&path).unwrap();
        assert_eq!(loaded["database"]["uri"], "[redacted]");
        assert!(
            !serde_json::to_string(&loaded).unwrap().contains("secret"),
            "loaded draft must not contain the database secret"
        );

        // Edit one structured field; leave the redacted URI untouched.
        let mut draft = loaded;
        draft["capture"]["interval_secs"] = json!(45);
        draft["privacy"]["skip_title_patterns"] = json!(["incognito", "", "  "]);
        draft["mcp"]["servers"] = json!([
            { "name": "docs", "url": "https://mcp.example", "enabled": true, "api_key_env": "" },
            { "name": "", "url": "", "enabled": false, "api_key_env": "" }
        ]);
        let saved = save_config_value_at(&path, &draft).unwrap();
        assert_eq!(saved["capture"]["interval_secs"], 45);
        assert_eq!(saved["database"]["uri"], "[redacted]");
        assert_eq!(
            saved["privacy"]["skip_title_patterns"],
            json!(["incognito"])
        );
        assert_eq!(saved["mcp"]["servers"].as_array().unwrap().len(), 1);

        let on_disk =
            crate::adapters::config_store::load(&path, &crate::daemon::providers::EmbeddedCatalog)
                .unwrap();
        assert_eq!(on_disk.capture.interval_secs, 45);
        assert_eq!(on_disk.chat.allowed_tools, vec!["read_note".to_string()]);
        assert_eq!(
            on_disk.database.uri,
            "postgres://user:secret@localhost/hyprrecal"
        );
        assert_eq!(
            on_disk.privacy.skip_title_patterns,
            vec!["incognito".to_string()]
        );
    }

    #[test]
    fn rejects_invalid_form_values() {
        let dir = temp_dir("invalid");
        let path = dir.join("config.json");
        let draft = serde_json::to_value(Config::default()).unwrap();

        let mut bad = draft.clone();
        bad["capture"]["interval_secs"] = json!(0);
        assert!(save_config_value_at(&path, &bad).is_err());
        assert!(!path.exists(), "invalid drafts are never written");

        let mut bad = draft;
        bad["mcp"]["enabled"] = json!(true);
        bad["mcp"]["allow_https_only"] = json!(true);
        bad["mcp"]["servers"] = json!([
            { "name": "local", "url": "http://127.0.0.1/mcp", "enabled": true, "api_key_env": "" }
        ]);
        assert!(save_config_value_at(&path, &bad).is_err());
    }

    #[test]
    fn saving_an_empty_local_model_id_writes_the_catalog_default() {
        let dir = temp_dir("empty-model-id");
        let path = dir.join("config.json");
        let mut draft = serde_json::to_value(Config::default()).unwrap();
        draft["ocr"]["model_id"] = json!("");
        draft["embeddings"]["model_id"] = json!("  ");
        let saved = save_config_value_at(&path, &draft).unwrap();
        assert_eq!(
            saved["ocr"]["model_id"],
            crate::daemon::models::DEFAULT_OCR_MODEL
        );
        assert_eq!(
            saved["embeddings"]["model_id"],
            crate::daemon::models::DEFAULT_EMBEDDING_MODEL
        );
        let cfg =
            crate::adapters::config_store::load(&path, &crate::daemon::providers::EmbeddedCatalog)
                .unwrap();
        assert_eq!(cfg.ocr.model_id, crate::daemon::models::DEFAULT_OCR_MODEL);
    }

    #[test]
    fn saving_a_legacy_endpoint_draft_keeps_the_http_provider() {
        let dir = temp_dir("legacy-provider");
        let path = dir.join("config.json");
        let mut draft = serde_json::to_value(Config::default()).unwrap();
        draft["ocr"]["enabled"] = json!(true);
        draft["ocr"]["endpoint"] = json!("https://ocr.example");
        draft["ocr"].as_object_mut().unwrap().remove("provider");
        draft["embeddings"]["enabled"] = json!(true);
        draft["embeddings"]["endpoint"] = json!("https://embed.example");
        draft["embeddings"]
            .as_object_mut()
            .unwrap()
            .remove("provider");
        let saved = save_config_value_at(&path, &draft).unwrap();
        assert_eq!(saved["ocr"]["provider"], "http");
        assert_eq!(saved["embeddings"]["provider"], "http");
        let cfg =
            crate::adapters::config_store::load(&path, &crate::daemon::providers::EmbeddedCatalog)
                .unwrap();
        assert_eq!(cfg.ocr.provider, "http");
        assert_eq!(cfg.embeddings.provider, "http");
    }

    #[test]
    fn invalid_existing_config_is_not_overwritten() {
        let dir = temp_dir("existing-invalid");
        let path = dir.join("config.json");
        let corrupt = "{not valid json";
        std::fs::write(&path, corrupt).unwrap();
        let draft = serde_json::to_value(Config::default()).unwrap();

        let error = save_config_value_at(&path, &draft).unwrap_err().to_string();
        assert!(error.contains("existing config"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), corrupt);
    }

    #[test]
    fn unset_database_uri_is_omitted_not_written_empty() {
        for redacted in ["", "[redacted]"] {
            let dir = temp_dir(&format!("no-uri-{}", redacted.len()));
            let path = dir.join("config.json");
            let mut draft = serde_json::to_value(Config::default()).unwrap();
            draft["database"]["uri"] = json!(redacted);
            draft["capture"]["interval_secs"] = json!(75);
            let saved = save_config_value_at(&path, &draft).unwrap();
            assert!(
                saved["database"].get("uri").is_none(),
                "saved draft must omit an unset URI (input {redacted:?})"
            );
            let raw: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert!(
                raw["database"].get("uri").is_none(),
                "config.json must leave an unset URI unset"
            );
            let cfg = crate::adapters::config_store::load(
                &path,
                &crate::daemon::providers::EmbeddedCatalog,
            )
            .unwrap();
            assert!(cfg.database.uri.is_empty());
            assert_eq!(cfg.capture.interval_secs, 75);
        }
    }
}
