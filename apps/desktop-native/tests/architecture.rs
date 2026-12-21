//! Architecture guard: enforces the dependency direction between layers.
//!
//! The daemon core owns domain rules and ports. It must not import adapters,
//! delivery modules, or I/O libraries. The NSH UI talks to the backend facade
//! and must not import daemon internals, adapters, or the composition root.
//! Test modules are excluded; adapter and integration tests cover real I/O.

use std::fs;
use std::path::{Path, PathBuf};

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            files.push(path);
        }
    }
    files
}

/// Strip the test module that starts at the first `#[cfg(test)]` marker.
fn production_source(source: &str) -> &str {
    match source.find("#[cfg(test)]") {
        Some(index) => &source[..index],
        None => source,
    }
}

fn assert_no_tokens(root: &Path, dir: &str, forbidden: &[&str], exclude: &[&str]) {
    let base = root.join(dir);
    for path in rust_files(&base) {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if exclude.contains(&name) {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap();
        let code = production_source(&source);
        for (line_number, line) in code.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            for token in forbidden {
                assert!(
                    !line.contains(token),
                    "{}:{} uses forbidden `{token}`: {}",
                    path.display(),
                    line_number + 1,
                    line.trim()
                );
            }
        }
    }
}

#[test]
fn daemon_core_depends_only_on_ports_and_pure_domain_code() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_no_tokens(
        root,
        "src/daemon",
        &[
            "crate::adapters",
            "crate::backend",
            "crate::ui",
            "crate::composition",
            "reqwest",
            "std::fs",
            "tokio::fs",
            "std::process",
            "tokio::process",
            "use png",
            "png::",
            "rusty_leveldb",
        ],
        &["test_support.rs"],
    );
}

#[test]
fn ui_uses_the_backend_facade_only() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_no_tokens(
        root,
        "src/ui",
        &[
            "crate::daemon",
            "crate::adapters",
            "crate::composition",
            "reqwest",
        ],
        &[],
    );
}

#[test]
fn backend_does_not_import_ui_or_the_composition_root() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_no_tokens(
        root,
        "src/backend",
        &["crate::ui", "crate::composition"],
        &[],
    );
}
