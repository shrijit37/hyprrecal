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
    let artifact = entry.runtime_dylib?;
    let path = model_dir(data_dir, entry.id).join(crate::daemon::models::RUNTIME_FILE);
    let meta = std::fs::metadata(&path).ok()?;
    (meta.is_file() && meta.len() == artifact.bytes).then_some(path)
}

/// Reject absolute paths, `..` components, and empty paths in archive
/// members before any entry type or name check.
fn validate_archive_member_path(path: &Path) -> Result<()> {
    use std::path::Component;
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("unsafe path in runtime tarball: {}", path.display());
            }
        }
    }
    if !has_normal {
        bail!("empty path in runtime tarball");
    }
    Ok(())
}

/// Extract the ONNX Runtime dylib from a downloaded release tarball into the
/// model install directory. Only the catalog's pinned regular-file member is
/// accepted, under its exact archive path, and its own size and SHA-256 are
/// verified before it is installed. Symlinks in the release layout are never
/// extracted; hard links and other special entries are rejected.
pub fn install_runtime_from_tarball(
    data_dir: &Path,
    entry: &ModelEntry,
    staging: &Path,
) -> Result<()> {
    use std::io::{Read, Write};
    let artifact = entry
        .runtime_dylib
        .context("runtime entry has no pinned dylib metadata")?;
    let file = entry
        .files
        .first()
        .context("runtime entry has no tarball file")?;
    let tarball_path = staging.join(file.name);
    let handle = std::fs::File::open(&tarball_path)
        .with_context(|| format!("opening {}", tarball_path.display()))?;
    let gz = flate2::read::GzDecoder::new(handle);
    let mut archive = tar::Archive::new(gz);
    let expected_member = Path::new(artifact.archive_member);
    validate_archive_member_path(expected_member)?;
    for file_entry in archive
        .entries()
        .with_context(|| "reading tarball entries")?
    {
        let mut file_entry = file_entry.with_context(|| "reading tarball entry")?;
        let path = file_entry
            .path()
            .with_context(|| "reading tarball entry path")?
            .into_owned();
        validate_archive_member_path(&path)?;
        let entry_type = file_entry.header().entry_type();
        if entry_type.is_symlink() {
            // The official release layout links libonnxruntime.so to the
            // versioned file; never follow or extract links.
            continue;
        }
        if entry_type.is_dir() {
            continue;
        }
        if !entry_type.is_file() {
            bail!(
                "unsupported entry type in runtime tarball: {}",
                path.display()
            );
        }
        if path != expected_member {
            continue;
        }
        let size = file_entry.header().size()?;
        if size != artifact.bytes {
            bail!(
                "runtime dylib member {} is {size} bytes, expected {}",
                path.display(),
                artifact.bytes
            );
        }
        let dest_dir = model_dir(data_dir, entry.id);
        std::fs::create_dir_all(&dest_dir)?;
        let dest = dest_dir.join(crate::daemon::models::RUNTIME_FILE);
        let tmp = unique_tmp_path(&dest);
        let write_result = (|| -> Result<()> {
            let mut out = create_private_file(&tmp)?;
            let mut hasher = Sha256::new();
            let mut total: u64 = 0;
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let read = file_entry
                    .read(&mut buffer)
                    .with_context(|| format!("reading {} from tarball", path.display()))?;
                if read == 0 {
                    break;
                }
                total = total.saturating_add(read as u64);
                if total > artifact.bytes {
                    bail!(
                        "runtime dylib member {} exceeds {} bytes",
                        path.display(),
                        artifact.bytes
                    );
                }
                hasher.update(&buffer[..read]);
                out.write_all(&buffer[..read])
                    .with_context(|| format!("writing {}", tmp.display()))?;
            }
            if total != artifact.bytes {
                bail!(
                    "runtime dylib member {} read {} bytes, expected {}",
                    path.display(),
                    total,
                    artifact.bytes
                );
            }
            let digest = hex_digest(&hasher.finalize());
            if digest != artifact.sha256 {
                bail!(
                    "runtime dylib member {} sha256 mismatch (got {digest})",
                    path.display()
                );
            }
            out.flush()
                .with_context(|| format!("flushing {}", tmp.display()))?;
            drop(out);
            std::fs::rename(&tmp, &dest)
                .with_context(|| format!("installing {}", dest.display()))?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&tmp);
            return Err(error);
        }
        return Ok(());
    }
    bail!(
        "runtime dylib member '{}' not found in {}",
        artifact.archive_member,
        file.name
    );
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
        // `DirEntry::metadata()` follows symlinks. Use `file_type()` so a
        // symlink can never be counted or make this recursion loop.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            total += dir_size(&entry.path());
        } else if kind.is_file() {
            total += entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        }
    }
    total
}

/// Verify one file's size and SHA-256 against the catalog entry.
pub fn verify_file(path: &Path, expected_sha256: &str, expected_bytes: u64) -> Result<()> {
    use std::io::Read;
    let meta = std::fs::metadata(path)
        .with_context(|| format!("reading metadata for {}", path.display()))?;
    if meta.len() != expected_bytes {
        bail!(
            "{} is {} bytes, expected {expected_bytes}",
            path.display(),
            meta.len()
        );
    }
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("opening {} for verification", path.display()))?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("reading {} for verification", path.display()))?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        hasher.update(&buffer[..read]);
    }
    if total != expected_bytes {
        bail!(
            "{} read {total} bytes, expected {expected_bytes}",
            path.display()
        );
    }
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
        let Some(artifact) = entry.runtime_dylib else {
            return false;
        };
        return std::fs::metadata(dir.join(crate::daemon::models::RUNTIME_FILE))
            .map(|meta| meta.is_file() && meta.len() == artifact.bytes)
            .unwrap_or(false);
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
    // Atomic: write a unique private sibling with owner-only permissions when
    // created, then rename over the manifest. A failed write never leaves the
    // temp file behind.
    let tmp = unique_tmp_path(&path);
    let result = (|| -> Result<()> {
        write_private_file(&tmp, &json)?;
        std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub(crate) fn unique_tmp_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp_name = format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    );
    match path.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut file = create_private_file(path)?;
    file.write_all(bytes)
        .with_context(|| format!("writing {}", path.display()))?;
    file.flush()
        .with_context(|| format!("flushing {}", path.display()))
}

fn create_private_file(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options
        .open(path)
        .with_context(|| format!("creating {}", path.display()))
}

/// Read the install manifest, if present.
pub fn read_manifest(data_dir: &Path, id: &str) -> Option<InstallManifest> {
    let path = model_dir(data_dir, id).join("install.json");
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Remove one installed model and its staging directory. Catalog entries
/// only; returns whether anything was removed.
pub fn remove_model(data_dir: &Path, id: &str) -> Result<bool> {
    if crate::daemon::models::entry(id).is_none() {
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
    if crate::daemon::models::entry(id).is_none() {
        bail!("unknown model id");
    }
    let staging = staging_dir(data_dir, id);
    if staging.is_dir() {
        std::fs::remove_dir_all(&staging)
            .with_context(|| format!("removing staging dir {}", staging.display()))?;
    }
    Ok(())
}

/// Remove every staging entry except `keep` (the persisted active download).
/// A crash before the state file records a download can leave partial files
/// that no state entry names, so startup prunes the rest.
pub fn prune_staging(data_dir: &Path, keep: Option<&str>) -> Result<()> {
    let root = models_dir(data_dir).join(".staging");
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("reading staging dir {}", root.display()));
        }
    };
    for entry in entries.flatten() {
        if keep == Some(entry.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        let path = entry.path();
        let Ok(kind) = std::fs::symlink_metadata(&path).map(|meta| meta.file_type()) else {
            continue;
        };
        if kind.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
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

    #[cfg(unix)]
    #[test]
    fn disk_usage_skips_symlinks_and_symlink_loops() {
        use std::os::unix::fs::symlink;
        let dir = tmp_dir();
        let id = "bge-small-en-v1.5";
        let model = model_dir(dir.path(), id);
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("model.onnx"), vec![0u8; 1000]).unwrap();
        symlink(&model, model.join("loop")).unwrap();
        symlink(dir.path(), model.join("outside")).unwrap();
        assert_eq!(disk_usage(dir.path(), id), 1000);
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = model_dir(dir.path(), entry.id).join("install.json");
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn remove_refuses_unknown_ids_and_outside_paths() {
        let dir = tmp_dir();
        std::fs::create_dir_all(models_dir(dir.path())).unwrap();
        // Unknown id with an unsafe name.
        assert!(remove_model(dir.path(), "../escape").is_err());
        // Unknown but otherwise safe id is still not a catalog model.
        assert!(remove_model(dir.path(), "unknown-model").is_err());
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
        assert!(remove_staging(dir.path(), "unknown-model").is_err());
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

    fn test_runtime_entry(archive_member: &'static str, dylib: &[u8]) -> ModelEntry {
        let mut hasher = Sha256::new();
        hasher.update(dylib);
        let sha: &'static str = Box::leak(hex_digest(&hasher.finalize()).into_boxed_str());
        ModelEntry {
            id: "test-runtime",
            kind: crate::daemon::models::ModelKind::Runtime,
            name: "Test runtime",
            license: "MIT",
            dimensions: 0,
            languages: "-",
            disk_bytes: dylib.len() as u64,
            files: Box::leak(
                vec![crate::daemon::models::ModelFile {
                    name: "runtime.tgz",
                    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/test.tgz",
                    sha256: sha,
                    bytes: 1,
                }]
                .into_boxed_slice(),
            ),
            runtime_dylib: Some(crate::daemon::models::RuntimeDylib {
                archive_member,
                sha256: sha,
                bytes: dylib.len() as u64,
            }),
            resources: crate::daemon::models::ResourceInfo {
                ram_bytes: 0,
                cpu_threads: 0,
                gpu_note: "CPU",
                intelligence: "Inference engine",
            },
        }
    }

    fn write_tgz(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        let file = std::fs::File::create(path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, *name, *data).unwrap();
        }
        builder.finish().unwrap();
        let mut encoder = builder.into_inner().unwrap();
        encoder.flush().unwrap();
        encoder.finish().unwrap();
    }

    #[test]
    fn archive_paths_reject_traversal_and_absolute_paths() {
        assert!(validate_archive_member_path(Path::new("../evil")).is_err());
        assert!(validate_archive_member_path(Path::new("a/../../b")).is_err());
        assert!(validate_archive_member_path(Path::new("/lib/libonnxruntime.so")).is_err());
        assert!(validate_archive_member_path(Path::new("")).is_err());
        assert!(
            validate_archive_member_path(Path::new("dist/lib/libonnxruntime.so.1.31.0")).is_ok()
        );
    }

    #[test]
    fn runtime_tarball_extracts_only_the_pinned_member_and_hash() {
        let dir = tmp_dir();
        let bytes = b"pinned runtime dylib bytes";
        let member = "dist/lib/libonnxruntime.so.1.31.0";
        let entry = test_runtime_entry(member, bytes);
        let staging = reset_staging(dir.path(), entry.id).unwrap();
        write_tgz(
            &staging.join("runtime.tgz"),
            &[
                ("dist/lib/libonnxruntime.so", b"link target"),
                (member, bytes),
            ],
        );
        install_runtime_from_tarball(dir.path(), &entry, &staging).unwrap();
        let installed = model_dir(dir.path(), entry.id).join(crate::daemon::models::RUNTIME_FILE);
        assert_eq!(std::fs::read(&installed).unwrap(), bytes);

        // A member with the right path but wrong bytes fails the pinned hash.
        let dir = tmp_dir();
        let staging = reset_staging(dir.path(), entry.id).unwrap();
        write_tgz(
            &staging.join("runtime.tgz"),
            &[(member, b"tampered runtime bytes!!")],
        );
        assert!(install_runtime_from_tarball(dir.path(), &entry, &staging).is_err());
        assert!(!model_dir(dir.path(), entry.id).exists());

        // A matching basename under another path is not accepted.
        let dir = tmp_dir();
        let staging = reset_staging(dir.path(), entry.id).unwrap();
        write_tgz(
            &staging.join("runtime.tgz"),
            &[("other/lib/libonnxruntime.so.1.31.0", bytes)],
        );
        assert!(install_runtime_from_tarball(dir.path(), &entry, &staging).is_err());
        assert!(!model_dir(dir.path(), entry.id).exists());
    }
}
