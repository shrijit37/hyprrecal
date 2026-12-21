//! models.dev provider and model metadata.
//!
//! The bundled seed is a trimmed gzip snapshot generated from
//! `https://models.dev/experimental/v2.0/api.json` by
//! `scripts/update-models-dev.py`. Runtime refreshes can cache the public index
//! and individual provider shards under `<data_dir>/models_dev/`. Provider
//! shards use the models.dev v2 JSON shape; the parser ignores fields the app
//! does not use.

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Gzip-compressed newline-delimited models.dev snapshot. The first line is
/// the provider index; each later line is one provider document.
const SEED: &[u8] = include_bytes!("../../assets/models_dev_seed.jsonl.gz");

const EMBEDDED_CACHE_LIMIT: usize = 32;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct CatalogIndex {
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderSummary>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProviderSummary {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default)]
    pub model_count: Option<usize>,
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub bytes: Option<usize>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProviderDoc {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelMeta>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ModelMeta {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub recommended_api: Option<String>,
    #[serde(default)]
    pub modalities: Option<Modalities>,
    #[serde(default)]
    pub capabilities: Option<Capabilities>,
    #[serde(default)]
    pub limit: Option<ModelLimit>,
    #[serde(default)]
    pub api: BTreeMap<String, ApiEndpoint>,
}

impl ModelMeta {
    pub fn display_name<'a>(&'a self, id: &'a str) -> &'a str {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(id)
    }

    pub fn is_vision(&self) -> bool {
        self.modalities.as_ref().is_some_and(|modalities| {
            modalities
                .input
                .iter()
                .any(|input| is_image_modality(input))
        })
    }

    pub fn supports_tools(&self) -> bool {
        self.capabilities
            .as_ref()
            .and_then(|capabilities| capabilities.tools.as_ref())
            .is_some_and(|tools| tools.supported)
    }

    pub fn context(&self) -> Option<u64> {
        self.limit.as_ref().and_then(|limit| limit.context)
    }

    pub fn output(&self) -> Option<u64> {
        self.limit.as_ref().and_then(|limit| limit.output)
    }
}

pub fn is_image_modality(input: &str) -> bool {
    let input = input.trim().to_ascii_lowercase();
    input == "image" || input.starts_with("image/")
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Modalities {
    #[serde(default)]
    pub input: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Capabilities {
    #[serde(default)]
    pub tools: Option<ToolCapability>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ToolCapability {
    #[serde(default)]
    pub supported: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ModelLimit {
    #[serde(default)]
    pub context: Option<u64>,
    #[serde(default)]
    pub output: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ApiEndpoint {
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub sdk: Option<SdkInfo>,
}

impl ApiEndpoint {
    pub fn base_url(&self) -> &str {
        self.base_url.trim()
    }

    pub fn sdk(&self) -> &str {
        self.sdk
            .as_ref()
            .and_then(|sdk| sdk.aisdk.as_deref())
            .map(str::trim)
            .unwrap_or("")
    }

    pub fn path(&self) -> Option<&str> {
        self.path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SdkInfo {
    #[serde(default)]
    pub aisdk: Option<String>,
}

/// Whether `id` is a valid models.dev provider slug and safe as a cache file
/// name.
pub fn valid_provider_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    id.len() <= 64
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

fn embedded_index_slot() -> &'static OnceLock<Option<CatalogIndex>> {
    static SLOT: OnceLock<Option<CatalogIndex>> = OnceLock::new();
    &SLOT
}

/// Provider summaries from the bundled models.dev seed.
pub fn embedded_index() -> Option<&'static CatalogIndex> {
    embedded_index_slot()
        .get_or_init(|| load_seed_index().ok())
        .as_ref()
}

fn load_seed_lines() -> Result<impl Iterator<Item = Result<String>>> {
    let decoder = GzDecoder::new(SEED);
    let reader = BufReader::new(decoder);
    Ok(reader
        .lines()
        .map(|line| line.context("reading bundled models.dev seed")))
}

fn load_seed_index() -> Result<CatalogIndex> {
    for line in load_seed_lines()? {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let index: CatalogIndex =
            serde_json::from_str(&line).context("parsing bundled models.dev index")?;
        return Ok(index);
    }
    bail!("bundled models.dev seed is empty")
}

fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn embedded_cache() -> &'static Mutex<BTreeMap<String, Arc<ProviderDoc>>> {
    static CACHE: OnceLock<Mutex<BTreeMap<String, Arc<ProviderDoc>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn cache_insert<K: Ord + Clone, V>(map: &mut BTreeMap<K, V>, key: K, value: V, limit: usize) {
    if !map.contains_key(&key)
        && map.len() >= limit
        && let Some(first) = map.keys().next().cloned()
    {
        map.remove(&first);
    }
    map.insert(key, value);
}

/// Load one provider document from the bundled models.dev seed.
pub fn embedded_provider(provider_id: &str) -> Option<Arc<ProviderDoc>> {
    if !valid_provider_id(provider_id) {
        return None;
    }
    if let Some(doc) = lock_or_recover(embedded_cache()).get(provider_id) {
        return Some(doc.clone());
    }
    let doc = Arc::new(load_embedded_provider(provider_id).ok()?);
    cache_insert(
        &mut lock_or_recover(embedded_cache()),
        provider_id.to_string(),
        doc.clone(),
        EMBEDDED_CACHE_LIMIT,
    );
    Some(doc)
}

fn load_embedded_provider(provider_id: &str) -> Result<ProviderDoc> {
    let needle = format!("\"id\":\"{provider_id}\"");
    let mut first = true;
    for line in load_seed_lines()? {
        let line = line?;
        if first {
            first = false;
            continue;
        }
        if !line.contains(&needle) {
            continue;
        }
        let doc: ProviderDoc =
            serde_json::from_str(&line).context("parsing bundled models.dev provider")?;
        if doc.id == provider_id {
            return Ok(doc);
        }
    }
    bail!("provider '{provider_id}' is not in the bundled models.dev seed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_seed_has_providers_and_models() {
        let index = embedded_index().expect("bundled seed has an index");
        assert!(index.providers.len() > 200, "{}", index.providers.len());
        for provider in [
            "openai",
            "anthropic",
            "google",
            "openrouter",
            "mistral",
            "cohere",
        ] {
            assert!(index.providers.contains_key(provider), "missing {provider}");
            let doc = embedded_provider(provider).expect("bundled provider");
            assert!(!doc.models.is_empty(), "{provider} has no models");
            assert_eq!(doc.id, provider);
        }
        let openai = embedded_provider("openai").expect("openai");
        let model = openai.models.get("gpt-4o-mini").expect("gpt-4o-mini");
        assert!(model.api.contains_key("chat-completions"));
        let embedding = openai
            .models
            .get("text-embedding-3-small")
            .expect("embedding model");
        assert_eq!(embedding.kind, "embedding");
        assert_eq!(embedding.output(), Some(1536));
        let mistral = embedded_provider("mistral").expect("mistral");
        assert!(
            mistral
                .models
                .values()
                .any(|model| model.api.contains_key("ocr")),
            "mistral OCR models are present"
        );
    }

    #[test]
    fn provider_ids_are_validated_as_safe_slugs() {
        for id in ["openai", "azure", "fireworks-ai", "302ai", "a.b_c"] {
            assert!(valid_provider_id(id), "{id}");
        }
        for id in ["", "../openai", "OpenAI", "bad id", "bad/id"] {
            assert!(!valid_provider_id(id), "{id}");
        }
    }
}
