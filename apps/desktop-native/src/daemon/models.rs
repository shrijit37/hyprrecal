//! Downloadable model catalog.
//!
//! A static, allowlisted table of every artifact the app can download. Each
//! entry pins exact file URLs and SHA-256 hashes, so the download manager can
//! verify bytes before install and never fetch from an unlisted source. The
//! same table carries the resource metadata the Settings page renders
//! (estimated disk, RAM, CPU threads, GPU need, and a quality note).
//!
//! Estimates are labeled as such in the UI; only `disk_usage` measured from
//! the installed directory is a real number.

use serde::{Deserialize, Serialize};

/// Kind of model, used by the UI and the local adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    /// Text embeddings (fastembed, BERT-family ONNX).
    Embeddings,
    /// OCR detection + recognition ONNX pair.
    Ocr,
    /// The ONNX Runtime shared library itself.
    Runtime,
}

impl ModelKind {
    pub fn label(self) -> &'static str {
        match self {
            ModelKind::Embeddings => "Embeddings",
            ModelKind::Ocr => "OCR",
            ModelKind::Runtime => "Runtime",
        }
    }
}

/// One file of a model: where to fetch it and how to verify it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFile {
    /// File name inside the model directory (`models/<id>/<name>`).
    pub name: &'static str,
    /// HTTPS URL. Only `huggingface.co`, `github.com`,
    /// `raw.githubusercontent.com`, and `objects.githubusercontent.com` are
    /// allowed (see `url_is_allowed`).
    pub url: &'static str,
    /// SHA-256 of the file contents.
    pub sha256: &'static str,
    /// Exact byte count; a download that does not match fails verification.
    pub bytes: u64,
}

/// Static resource metadata for one catalog entry. Serialized flat and
/// camelCase inside `ModelStatus` so the GUI reads `ramBytes`, `cpuThreads`,
/// `gpuNote`, and `intelligence` directly.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceInfo {
    /// Estimated peak RSS while the model runs, in bytes.
    pub ram_bytes: u64,
    /// Recommended intra-op threads (the config default also uses this).
    pub cpu_threads: usize,
    /// What accelerator the entry needs. CPU-only for everything today.
    pub gpu_note: &'static str,
    /// Short quality note rendered as the "intelligence" column.
    pub intelligence: &'static str,
}

/// The dylib extracted from a runtime release tarball. The tarball itself is
/// pinned by `ModelFile`; this pins the exact regular-file member inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeDylib {
    /// Exact archive member path (no leading `/`, no `..` components).
    pub archive_member: &'static str,
    /// SHA-256 of the extracted dylib contents.
    pub sha256: &'static str,
    /// Extracted dylib size in bytes.
    pub bytes: u64,
}

/// One downloadable model.
#[derive(Debug, Clone)]
pub struct ModelEntry {
    /// Stable id used in config (`model_id`) and directory names.
    pub id: &'static str,
    pub kind: ModelKind,
    /// Human name shown in the UI.
    pub name: &'static str,
    pub license: &'static str,
    /// Embedding output dimension (0 for OCR/runtime entries).
    pub dimensions: usize,
    /// Language note shown in the UI.
    pub languages: &'static str,
    /// Installed storage estimate: sum of `files[].bytes` for regular models,
    /// or the extracted dylib size for runtime entries.
    pub disk_bytes: u64,
    pub files: &'static [ModelFile],
    /// Runtime entries download a `.tgz` and install this extracted member.
    pub runtime_dylib: Option<RuntimeDylib>,
    pub resources: ResourceInfo,
}

/// The ONNX Runtime shared library for the local platform. Windows/macOS are
/// listed for completeness; Linux is the supported HyprRecal platform.
#[cfg(target_os = "linux")]
pub const RUNTIME_FILE: &str = "libonnxruntime.so";
#[cfg(target_os = "macos")]
pub const RUNTIME_FILE: &str = "libonnxruntime.dylib";
#[cfg(target_os = "windows")]
pub const RUNTIME_FILE: &str = "onnxruntime.dll";

/// Everything downloadable: runtime first, then OCR, then embeddings.
pub const MODELS: &[ModelEntry] = &[
    // -- ONNX Runtime 1.31.0 (ort 2.0.0-rc.15 targets api-25) -----------
    // The release tarball is fetched and the dylib inside it is extracted
    // and verified by its own sha256 (see ModelFile notes below).
    // The x86_64 tarball must not appear on aarch64, where `runtime_entry`
    // would pick it first and install an incompatible dylib.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    ModelEntry {
        id: "onnxruntime-linux-x64",
        kind: ModelKind::Runtime,
        name: "ONNX Runtime 1.31 (Linux x86_64)",
        license: "MIT",
        dimensions: 0,
        languages: "-",
        disk_bytes: 29_345_384,
        files: &[ModelFile {
            name: "onnxruntime-linux-x64-1.31.0.tgz",
            url: "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-linux-x64-1.31.0.tgz",
            // SHA-256 and size of the downloaded tarball. `disk_bytes` and
            // `runtime_dylib` pin the extracted library instead.
            sha256: "cc5c72baf5ae5c8238a6841f0897227be2d02826b9cf98eaf02fdefaeeb03a57",
            bytes: 11_408_003,
        }],
        runtime_dylib: Some(RuntimeDylib {
            archive_member: "onnxruntime-linux-x64-1.31.0/lib/libonnxruntime.so.1.31.0",
            sha256: "469849977cb60744ea160927e1a3a0643fd4c55c0aff743251c6d293402e334e",
            bytes: 29_345_384,
        }),
        resources: ResourceInfo {
            ram_bytes: 60 * 1024 * 1024,
            cpu_threads: 0,
            gpu_note: "CPU",
            intelligence: "Inference engine",
        },
    },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    ModelEntry {
        id: "onnxruntime-linux-aarch64",
        kind: ModelKind::Runtime,
        name: "ONNX Runtime 1.31 (Linux arm64)",
        license: "MIT",
        dimensions: 0,
        languages: "-",
        // Extracted dylib size; the downloaded tarball is 10_331_104 bytes.
        disk_bytes: 25_266_408,
        files: &[ModelFile {
            name: "onnxruntime-linux-aarch64-1.31.0.tgz",
            url: "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-linux-aarch64-1.31.0.tgz",
            // SHA-256 and size of the downloaded tarball; `runtime_dylib`
            // pins the extracted library.
            sha256: "c5b8b3cca31f3d643a3b313b8f42e2d0f16a4fcefd02cda343d97bd5306afaab",
            bytes: 10_331_104,
        }],
        runtime_dylib: Some(RuntimeDylib {
            archive_member: "onnxruntime-linux-aarch64-1.31.0/lib/libonnxruntime.so.1.31.0",
            sha256: "595c7f7a6775f5c7b3d567c3ed94c04f722092575abcc092560f5208a54daf99",
            bytes: 25_266_408,
        }),
        resources: ResourceInfo {
            ram_bytes: 60 * 1024 * 1024,
            cpu_threads: 0,
            gpu_note: "CPU",
            intelligence: "Inference engine",
        },
    },
    // -- OCR: PP-OCR English mobile pair (PaddleOCR -> ONNX, Apache-2.0) ----
    ModelEntry {
        id: "ppocr-en-mobile",
        kind: ModelKind::Ocr,
        name: "PP-OCR English (mobile)",
        license: "Apache-2.0",
        dimensions: 0,
        languages: "English + digits",
        disk_bytes: 4_306_021,
        files: &[
            ModelFile {
                name: "det.onnx",
                url: "https://huggingface.co/SWHL/RapidOCR/resolve/main/PP-OCRv4/en_PP-OCRv3_det_infer.onnx",
                sha256: "f139598bc2af4e4b6fe98dec11574e30edfdd91fc94ac1425c18ace3bd5a866b",
                bytes: 2_423_224,
            },
            ModelFile {
                name: "rec.onnx",
                url: "https://huggingface.co/SWHL/RapidOCR/resolve/main/PP-OCRv1/en_number_mobile_v2.0_rec_infer.onnx",
                sha256: "e679ba625c544444be78292a50d9e1af9caa1569239a88bb8b864cb688b11c01",
                bytes: 1_882_607,
            },
            ModelFile {
                name: "dict.txt",
                url: "https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils/en_dict.txt",
                sha256: "5662df9d2d03f0e8ca0d3b0649d6acbab904b6a14b3d3521463c71c37c668ce3",
                bytes: 190,
            },
        ],
        runtime_dylib: None,
        resources: ResourceInfo {
            ram_bytes: 250 * 1024 * 1024,
            cpu_threads: 2,
            gpu_note: "None (CPU)",
            intelligence: "Strong on UI text",
        },
    },
    // -- Embeddings: BGE small English v1.5 (fp32) --------------------------
    ModelEntry {
        id: "bge-small-en-v1.5",
        kind: ModelKind::Embeddings,
        name: "BGE small English v1.5",
        license: "MIT",
        dimensions: 384,
        languages: "English",
        disk_bytes: 133_806_060,
        files: &[
            ModelFile {
                name: "model.onnx",
                url: "https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/main/onnx/model.onnx",
                sha256: "828e1496d7fabb79cfa4dcd84fa38625c0d3d21da474a00f08db0f559940cf35",
                bytes: 133_093_490,
            },
            ModelFile {
                name: "tokenizer.json",
                url: "https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/main/tokenizer.json",
                sha256: "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66",
                bytes: 711_396,
            },
            ModelFile {
                name: "config.json",
                url: "https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/main/config.json",
                sha256: "fa73f90bf92c8cace1fbcb709626306f2bdbc9ea3e5b5f94b440df9b6aa56350",
                bytes: 683,
            },
            ModelFile {
                name: "special_tokens_map.json",
                url: "https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/main/special_tokens_map.json",
                sha256: "b6d346be366a7d1d48332dbc9fdf3bf8960b5d879522b7799ddba59e76237ee3",
                bytes: 125,
            },
            ModelFile {
                name: "tokenizer_config.json",
                url: "https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/main/tokenizer_config.json",
                sha256: "9261e7d79b44c8195c1cada2b453e55b00aeb81e907a6664974b4d7776172ab3",
                bytes: 366,
            },
        ],
        runtime_dylib: None,
        resources: ResourceInfo {
            ram_bytes: 350 * 1024 * 1024,
            cpu_threads: 2,
            gpu_note: "None (CPU)",
            intelligence: "Best small (MTEB ~62)",
        },
    },
    // -- Embeddings: BGE small English v1.5 (int8 quantized) ----------------
    ModelEntry {
        id: "bge-small-en-v1.5-q",
        kind: ModelKind::Embeddings,
        name: "BGE small English v1.5 (quantized)",
        license: "MIT",
        dimensions: 384,
        languages: "English",
        disk_bytes: 67_179_163,
        files: &[
            ModelFile {
                name: "model.onnx",
                url: "https://huggingface.co/Qdrant/bge-small-en-v1.5-onnx-Q/resolve/main/model_optimized.onnx",
                sha256: "51f1bd0addd6e859e42c2c8021a5e5461385bb676a649f4b269aa445449f2431",
                bytes: 66_465_124,
            },
            ModelFile {
                name: "tokenizer.json",
                url: "https://huggingface.co/Qdrant/bge-small-en-v1.5-onnx-Q/resolve/main/tokenizer.json",
                sha256: "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66",
                bytes: 711_396,
            },
            ModelFile {
                name: "config.json",
                url: "https://huggingface.co/Qdrant/bge-small-en-v1.5-onnx-Q/resolve/main/config.json",
                sha256: "13582bcf2effc85b7bf3d3f5532e686bc1c9ce86bb009d10f0ec33cbe92299dd",
                bytes: 706,
            },
            ModelFile {
                name: "special_tokens_map.json",
                url: "https://huggingface.co/Qdrant/bge-small-en-v1.5-onnx-Q/resolve/main/special_tokens_map.json",
                sha256: "5d5b662e421ea9fac075174bb0688ee0d9431699900b90662acd44b2a350503a",
                bytes: 695,
            },
            ModelFile {
                name: "tokenizer_config.json",
                url: "https://huggingface.co/Qdrant/bge-small-en-v1.5-onnx-Q/resolve/main/tokenizer_config.json",
                sha256: "0b29c7bfc889e53b36d9dd3e686dd4300f6525110eaa98c76a5dafceb2029f53",
                bytes: 1_242,
            },
        ],
        runtime_dylib: None,
        resources: ResourceInfo {
            ram_bytes: 120 * 1024 * 1024,
            cpu_threads: 2,
            gpu_note: "None (CPU)",
            intelligence: "Good (quantized)",
        },
    },
    // -- Embeddings: paraphrase multilingual MiniLM --------------------------
    ModelEntry {
        id: "paraphrase-multilingual-minilm",
        kind: ModelKind::Embeddings,
        name: "Paraphrase multilingual MiniLM",
        license: "Apache-2.0",
        dimensions: 384,
        languages: "50+ languages",
        disk_bytes: 487_352_872,
        files: &[
            ModelFile {
                name: "model.onnx",
                url: "https://huggingface.co/Xenova/paraphrase-multilingual-MiniLM-L12-v2/resolve/main/onnx/model.onnx",
                sha256: "185ae63f47e17a7e8d30d0e6a3cde6a6e4b79bc5b81666ecffc279a6856ca113",
                bytes: 470_268_510,
            },
            ModelFile {
                name: "tokenizer.json",
                url: "https://huggingface.co/Xenova/paraphrase-multilingual-MiniLM-L12-v2/resolve/main/tokenizer.json",
                sha256: "b60b6b43406a48bf3638526314f3d232d97058bc93472ff2de930d43686fa441",
                bytes: 17_082_913,
            },
            ModelFile {
                name: "config.json",
                url: "https://huggingface.co/Xenova/paraphrase-multilingual-MiniLM-L12-v2/resolve/main/config.json",
                sha256: "05b570bff786faa5c4604152aa16f19f77ed6dfc31e47dd0f3dd987078693ac7",
                bytes: 673,
            },
            ModelFile {
                name: "special_tokens_map.json",
                url: "https://huggingface.co/Xenova/paraphrase-multilingual-MiniLM-L12-v2/resolve/main/special_tokens_map.json",
                sha256: "06e405a36dfe4b9604f484f6a1e619af1a7f7d09e34a8555eb0b77b66318067f",
                bytes: 280,
            },
            ModelFile {
                name: "tokenizer_config.json",
                url: "https://huggingface.co/Xenova/paraphrase-multilingual-MiniLM-L12-v2/resolve/main/tokenizer_config.json",
                sha256: "3f5961b9ac86288cccdb97f32fb848d6187c78e1603958c53f3ea1f296b7d8a2",
                bytes: 496,
            },
        ],
        runtime_dylib: None,
        resources: ResourceInfo {
            ram_bytes: 600 * 1024 * 1024,
            cpu_threads: 2,
            gpu_note: "None (CPU)",
            intelligence: "Good, multilingual",
        },
    },
];

/// Look up one catalog entry by id.
pub fn entry(id: &str) -> Option<&'static ModelEntry> {
    MODELS.iter().find(|m| m.id == id)
}

/// The default embedding model id.
pub const DEFAULT_EMBEDDING_MODEL: &str = "bge-small-en-v1.5";
/// The default OCR model id.
pub const DEFAULT_OCR_MODEL: &str = "ppocr-en-mobile";

/// The runtime entry for the current platform.
pub fn runtime_entry() -> Option<&'static ModelEntry> {
    MODELS.iter().find(|m| m.kind == ModelKind::Runtime)
}

/// Whether a URL host is one of the allowlisted download sources. Includes
/// the CDN hosts GitHub and HuggingFace redirect large files to.
pub fn url_is_allowed(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    matches!(
        parsed.host_str(),
        Some("huggingface.co")
            | Some("github.com")
            | Some("raw.githubusercontent.com")
            | Some("objects.githubusercontent.com")
            | Some("release-assets.githubusercontent.com")
            | Some("cdn-lfs.huggingface.co")
            | Some("cdn-lfs-us-1.huggingface.co")
            | Some("us.aws.cdn.hf.co")
            | Some("eu.aws.cdn.hf.co")
            | Some("transfer.xethub.hf.co")
    )
}

/// A 64-char lowercase hex sha256. Used by catalog tests.
#[cfg(test)]
fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// True when `bytes` are a gzip member (magic 0x1f 0x8b).
pub fn is_gzip(bytes: &[u8]) -> bool {
    bytes.len() > 2 && bytes[0] == 0x1f && bytes[1] == 0x8b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_ids_are_unique_and_nonempty() {
        let mut ids: Vec<&str> = Vec::new();
        for model in MODELS {
            assert!(!model.id.is_empty());
            assert!(!model.name.is_empty());
            assert!(!ids.contains(&model.id), "duplicate id {}", model.id);
            ids.push(model.id);
        }
        assert!(!ids.is_empty());
    }

    #[test]
    fn embedding_dimensions_match_fastembed() {
        for model in MODELS.iter().filter(|m| m.kind == ModelKind::Embeddings) {
            assert_eq!(model.dimensions, 384, "{}", model.id);
        }
    }

    #[test]
    fn file_hashes_are_lowercase_sha256_and_sizes_match_disk_totals() {
        for model in MODELS {
            assert!(!model.files.is_empty(), "{}", model.id);
            let total: u64 = model.files.iter().map(|f| f.bytes).sum();
            if model.kind == ModelKind::Runtime {
                // The runtime downloads a release tarball that is deleted
                // after the dylib is extracted. The card shows the installed
                // dylib size, so the download total intentionally differs.
                assert_eq!(model.files.len(), 1, "{}", model.id);
                let artifact = model
                    .runtime_dylib
                    .unwrap_or_else(|| panic!("{}: missing extracted dylib", model.id));
                assert_eq!(model.disk_bytes, artifact.bytes, "{}", model.id);
                assert_eq!(total, model.files[0].bytes, "{}", model.id);
                assert!(artifact.bytes > 0, "{}", model.id);
                assert!(is_sha256(artifact.sha256), "{}", model.id);
                assert_ne!(
                    artifact.sha256, model.files[0].sha256,
                    "{}: tarball and dylib hashes must be pinned separately",
                    model.id
                );
                let member = std::path::Path::new(artifact.archive_member);
                assert!(member.is_relative(), "{}", model.id);
                assert!(
                    member
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_))),
                    "{}: unsafe archive member {}",
                    model.id,
                    artifact.archive_member
                );
            } else {
                assert!(model.runtime_dylib.is_none(), "{}", model.id);
                assert_eq!(total, model.disk_bytes, "{}", model.id);
            }
            for file in model.files {
                assert!(is_sha256(file.sha256), "{}: {}", model.id, file.name);
                assert!(file.bytes > 0, "{}: {}", model.id, file.name);
                assert!(url_is_allowed(file.url), "{}: {}", model.id, file.url);
            }
        }
    }

    #[test]
    fn default_models_exist_in_catalog() {
        assert!(entry(DEFAULT_EMBEDDING_MODEL).is_some());
        assert!(entry(DEFAULT_OCR_MODEL).is_some());
        assert!(entry(DEFAULT_OCR_MODEL).is_some_and(|m| m.kind == ModelKind::Ocr));
        let runtime = runtime_entry().expect("runtime entry for this platform");
        assert_eq!(runtime.kind, ModelKind::Runtime);
        // Exactly one runtime entry compiles per platform, so an arm64 build
        // can never fall through to the x86_64 tarball.
        assert_eq!(
            MODELS
                .iter()
                .filter(|m| m.kind == ModelKind::Runtime)
                .count(),
            1
        );
    }

    #[test]
    fn url_allowlist_blocks_other_hosts() {
        assert!(!url_is_allowed("http://huggingface.co/x"));
        assert!(!url_is_allowed("https://evil.example/model.onnx"));
        assert!(!url_is_allowed("not a url"));
        assert!(url_is_allowed("https://huggingface.co/a/b/resolve/main/m"));
        assert!(url_is_allowed(
            "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/x.tgz"
        ));
        // CDN redirect targets stay allowlisted.
        assert!(url_is_allowed(
            "https://release-assets.githubusercontent.com/github-production-release-asset/x"
        ));
        assert!(url_is_allowed("https://us.aws.cdn.hf.co/xet-bridge-us/x"));
        assert!(!url_is_allowed("https://us.evil.cdn.hf.co/x"));
    }

    #[test]
    fn gzip_magic_is_detected() {
        assert!(is_gzip(&[0x1f, 0x8b, 0x08, 0x00]));
        assert!(!is_gzip(b"PK\x03\x04"));
        assert!(!is_gzip(&[0x1f]));
    }
}
