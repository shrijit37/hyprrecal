//! Filesystem persistence for the typed daemon config document.
//!
//! Validation and normalization stay on `Config` in the core; this adapter
//! owns reading, writing, and creating the default file.

use anyhow::{Context, Result};
use std::fs;
use std::path::Path;

use crate::daemon::config::{Config, preserve_legacy_providers};
use crate::daemon::ports::ModelMetadata;

/// Load, normalize, and validate a config file.
pub fn load(path: &Path, metadata: &dyn ModelMetadata) -> Result<Config> {
    let raw =
        fs::read_to_string(path).with_context(|| format!("reading config {}", path.display()))?;
    let mut value: serde_json::Value =
        serde_json::from_str(&raw).with_context(|| format!("parsing config {}", path.display()))?;
    preserve_legacy_providers(&mut value);
    let mut cfg: Config = serde_json::from_value(value)
        .with_context(|| format!("parsing config {}", path.display()))?;
    cfg.normalize_providers();
    cfg.normalize_local_model_ids();
    cfg.validate_with(metadata)?;
    Ok(cfg)
}

/// Load the config, or create and persist the default document when missing.
pub fn load_or_default(path: &Path, metadata: &dyn ModelMetadata) -> Result<Config> {
    if path.exists() {
        return load(path, metadata);
    }
    let cfg = Config::default();
    save(&cfg, path)?;
    Ok(cfg)
}

/// Write a config document with stable pretty formatting and a trailing newline.
pub fn save(cfg: &Config, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut json = serde_json::to_string_pretty(cfg)?;
    json.push('\n');
    fs::write(path, json)?;
    Ok(())
}
