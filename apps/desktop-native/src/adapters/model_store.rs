//! Filesystem store for downloaded local models.
//!
//! Layout under the resolved data directory:
//! - `models/<id>/<file>`        installed, hash-verified model files
//! - `models/<id>/install.json`  install manifest (id, files, verified time)
//! - `models/.staging/<id>/`     partial downloads, never treated as installed
//!
//! The manager owns download state; this module only reads and writes files.
//! Delete refuses ids that are not in the catalog or that resolve outside
//! `models/`.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use crate::daemon::models::ModelEntry;

/// Models directory under the data directory.
pub fn models_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("models")
}

/// Install directory for one model id. The id must already be validated.
pub fn model_dir(data_dir: &Path, id: &str) -> PathBuf {
    models_dir(data_dir).join(id)
}

/// Staging directory used while a model downloads.
pub fn staging_dir(data_dir: &Path, id: &str) -> PathBuf {
    models_dir(data_dir).join(".staging").join(id)
}

/// Path of the ONNX Runtime shared library once installed.
pub fn runtime_dylib_path(data_dir: &Path) -> Option<PathBuf> {
    let entry = crate::daemon::models::runtime_entry()?;
    let path = model_dir(data_dir, entry.id).join(crate::daemon::models::RUNTIME_FILE);
    path.is_file().then_some(path)
}

/// Extract the ONNX Runtime dylib from a downloaded release tarball into the
/// model install directory. Runtime entries download a `.tgz`; every other
/// kind installs its files as-is.
pub fn install_runtime_from_tarball(
    data_dir: &Path,
    entry: &ModelEntry,
    staging: &Path,
) -> Result<()> {
    use std::io::Read;
    let tarball_name = entry.files.first().map(|f| f.name).unwrap_or_default();
    let tarball_path = staging.join(tarball_name);
    let file = std::fs::File::open(&tarball_path)
        .with_context(|| format!("opening {}", tarball_path.display()))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);
    let dylib_name = crate::daemon::models::RUNTIME_FILE;
    let mut installed = false;
    for file_entry in archive
        .entries()
        .with_context(|| "reading tarball entries")?
    {
        let mut file_entry = file_entry.with_context(|| "reading tarball entry")?;
        // Symlinks in the release layout (libonnxruntime.so ->
        // libonnxruntime.so.1.31.0) read as empty; only take real files.
        if file_entry.header().entry_type().is_symlink() {
            continue;
        }
        let name = file_entry
            .path()
            .with_context(|| "reading tarball entry path")?
            .to_string_lossy()
            .to_string();
        let base = name.rsplit('/').next().unwrap_or(&name).to_string();
        // Match the versioned runtime dylib inside the release layout:
        // lib/libonnxruntime.so.1.31.0 (Linux), libonnxruntime.1.dylib
        // (macOS), onnxruntime.dll (Windows). The unversioned name is a
        // symlink and was skipped above.
        let matches = base.starts_with("libonnxruntime.so.")
            || (base.starts_with("libonnxruntime.") && base.ends_with(".dylib"))
            || base.starts_with("onnxruntime.dll");
        if !matches || file_entry.header().entry_type().is_dir() {
            continue;
        }
        let mut bytes = Vec::new();
        file_entry
            .read_to_end(&mut bytes)
            .with_context(|| format!("reading {name} from tarball"))?;
        if bytes.is_empty() {
            continue;
        }
        let dest = model_dir(data_dir, entry.id);
        std::fs::create_dir_all(&dest)?;
        std::fs::write(dest.join(dylib_name), &bytes)?;
        installed = true;
        break;
    }
    if !installed {
        bail!("runtime dylib not found inside {tarball_name}");
    }
    Ok(())
}

/// Installed-model manifest written after every file verified.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallManifest {
    pub id: String,
    pub files: Vec<ManifestFile>,
    pub installed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestFile {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
}

/// A catalog id is a safe single path segment.
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id != ".staging"
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Measure the real on-disk size of one installed model (its directory only).
/// Missing directories read as zero.
pub fn disk_usage(data_dir: &Path, id: &str) -> u64 {
    let dir = model_dir(data_dir, id);
    dir_size(&dir)
}

/// Recursive file-size walk. Symlinks are not followed.
pub fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            total += dir_size(&entry.path());
        } else if meta.is_file() {
            total += meta.len();
        }
    }
    total
}

/// Verify one file's size and SHA-256 against the catalog entry.
pub fn verify_file(path: &Path, expected_sha256: &str, expected_bytes: u64) -> Result<()> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("reading metadata for {}", path.display()))?;
    if meta.len() != expected_bytes {
        bail!(
            "{} is {} bytes, expected {expected_bytes}",
            path.display(),
            meta.len()
        );
    }
    let bytes = std::fs::read(path)
        .with_context(|| format!("reading {} for verification", path.display()))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let digest = hex_digest(&hasher.finalize());
    if digest != expected_sha256 {
        bail!("{} hash mismatch (got {digest})", path.display());
    }
    Ok(())
}

/// Whether every catalog file is present with the expected byte size and the
/// install manifest exists. This is the cheap readiness check used on every
/// snapshot poll; byte contents were hash-verified once at download time and
/// a corrupted file fails loudly at session load. Runtime entries are
/// installed by extracting the dylib from the tarball, so their check looks
/// for the extracted library instead of the archive.
pub fn is_installed(data_dir: &Path, entry: &ModelEntry) -> bool {
    let dir = model_dir(data_dir, entry.id);
    if !dir.is_dir() || !dir.join("install.json").is_file() {
        return false;
    }
    if entry.kind == crate::daemon::models::ModelKind::Runtime {
        return dir.join(crate::daemon::models::RUNTIME_FILE).is_file();
    }
    entry.files.iter().all(|file| {
        std::fs::metadata(dir.join(file.name))
            .map(|meta| meta.is_file() && meta.len() == file.bytes)
            .unwrap_or(false)
    })
}

/// Write the install manifest after a successful install.
pub fn write_manifest(data_dir: &Path, entry: &ModelEntry, installed_at: &str) -> Result<()> {
    let manifest = InstallManifest {
        id: entry.id.to_string(),
        files: entry
            .files
            .iter()
            .map(|file| ManifestFile {
                name: file.name.to_string(),
                sha256: file.sha256.to_string(),
                bytes: file.bytes,
            })
            .collect(),
        installed_at: installed_at.to_string(),
    };
    let path = model_dir(data_dir, entry.id).join("install.json");
    let json = serde_json::to_vec_pretty(&manifest)?;
    // Atomic: write beside the target then rename over it.
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Read the install manifest, if present.
pub fn read_manifest(data_dir: &Path, id: &str) -> Option<InstallManifest> {
    let path = model_dir(data_dir, id).join("install.json");
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Remove one installed model and its staging directory. Catalog entries and
/// safe ids only; returns whether anything was removed.
pub fn remove_model(data_dir: &Path, id: &str) -> Result<bool> {
    if crate::daemon::models::entry(id).is_none() && !safe_id(id) {
        bail!("unknown model id");
    }
    let dir = model_dir(data_dir, id);
    // Refuse anything that escapes models/ (defensive: safe ids cannot).
    if !dir.starts_with(models_dir(data_dir)) || dir == models_dir(data_dir) {
        bail!("model path escapes the models directory");
    }
    let mut removed = false;
    if dir.is_dir() {
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("removing model dir {}", dir.display()))?;
        removed = true;
    }
    let staging = staging_dir(data_dir, id);
    if staging.is_dir() {
        std::fs::remove_dir_all(&staging).ok();
    }
    Ok(removed)
}

/// Ensure the staging directory exists and is empty for a fresh download.
pub fn reset_staging(data_dir: &Path, id: &str) -> Result<PathBuf> {
    let staging = staging_dir(data_dir, id);
    if staging.is_dir() {
        std::fs::remove_dir_all(&staging)?;
    }
    std::fs::create_dir_all(&staging)?;
    Ok(staging)
}

/// Remove one model's staging directory, if present. Failed and cancelled
/// downloads call this so partial bytes do not linger on disk.
pub fn remove_staging(data_dir: &Path, id: &str) -> Result<()> {
    // Same rule as remove_model: catalog ids are allowed (they can contain
    // dots), anything else must be a safe single path segment.
    if crate::daemon::models::entry(id).is_none() && !safe_id(id) {
        bail!("unknown model id");
    }
    let staging = staging_dir(data_dir, id);
    if staging.is_dir() {
        std::fs::remove_dir_all(&staging)
            .with_context(|| format!("removing staging dir {}", staging.display()))?;
    }
    Ok(())
}

fn hex_digest(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir() -> tempfile::TempDir {
        tempfile::TempDir::new().unwrap()
    }

    #[test]
    fn disk_usage_measures_real_files() {
        let dir = tmp_dir();
        let id = "bge-small-en-v1.5";
        let model = model_dir(dir.path(), id);
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("model.onnx"), vec![0u8; 1000]).unwrap();
        std::fs::write(model.join("tokenizer.json"), vec![0u8; 50]).unwrap();
        assert_eq!(disk_usage(dir.path(), id), 1050);
        assert_eq!(disk_usage(dir.path(), "missing-model"), 0);
    }

    #[test]
    fn manifest_round_trips() {
        let dir = tmp_dir();
        let entry = crate::daemon::models::entry(crate::daemon::models::DEFAULT_OCR_MODEL)
            .unwrap()
            .clone();
        std::fs::create_dir_all(model_dir(dir.path(), entry.id)).unwrap();
        write_manifest(dir.path(), &entry, "2026-01-01T00:00:00Z").unwrap();
        let manifest = read_manifest(dir.path(), entry.id).unwrap();
        assert_eq!(manifest.id, entry.id);
        assert_eq!(manifest.files.len(), entry.files.len());
        assert!(read_manifest(dir.path(), "never-installed").is_none());
    }

    #[test]
    fn remove_refuses_unknown_ids_and_outside_paths() {
        let dir = tmp_dir();
        std::fs::create_dir_all(models_dir(dir.path())).unwrap();
        // Unknown id with an unsafe name.
        assert!(remove_model(dir.path(), "../escape").is_err());
        // Unknown but safe id: nothing to remove, still fine.
        assert!(remove_model(dir.path(), "unknown-model").is_ok());
        // The models root itself must never be removed.
        assert!(remove_model(dir.path(), "").is_err());
    }

    #[test]
    fn staging_is_reset_between_downloads() {
        let dir = tmp_dir();
        let staging = reset_staging(dir.path(), "bge-small-en-v1.5").unwrap();
        std::fs::write(staging.join("partial.part"), b"abc").unwrap();
        let staging2 = reset_staging(dir.path(), "bge-small-en-v1.5").unwrap();
        assert_eq!(staging, staging2);
        assert!(!staging.join("partial.part").exists());
    }

    #[test]
    fn remove_staging_clears_partial_bytes_and_rejects_bad_ids() {
        let dir = tmp_dir();
        let staging = reset_staging(dir.path(), "bge-small-en-v1.5").unwrap();
        std::fs::write(staging.join("partial.part"), b"abc").unwrap();
        remove_staging(dir.path(), "bge-small-en-v1.5").unwrap();
        assert!(!staging.exists());
        // Removing an absent staging dir is a no-op.
        remove_staging(dir.path(), "bge-small-en-v1.5").unwrap();
        assert!(remove_staging(dir.path(), "../escape").is_err());
    }

    #[test]
    fn verify_file_checks_size_and_hash() {
        let dir = tmp_dir();
        let path = dir.path().join("f.bin");
        std::fs::write(&path, b"hello").unwrap();
        // sha256("hello")
        let good = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(verify_file(&path, good, 5).is_ok());
        assert!(verify_file(&path, good, 4).is_err());
        assert!(verify_file(&path, &"0".repeat(64), 5).is_err());
    }
}
