//! models.dev metadata adapter: cache-file reads, HTTPS refreshes, and the
//! bundled offline fallback.
//!
//! Network refreshes fetch only public JSON from `https://models.dev` with a
//! host allowlist, no redirects, and bounded response sizes. The adapter
//! never sends API keys and never writes secrets.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime};

use crate::adapters::private_fs::write_atomic;
use crate::daemon::models_dev::{
    CatalogIndex, ProviderDoc, embedded_index, embedded_provider, valid_provider_id,
};
use crate::daemon::ports::ModelMetadata;

/// Gzip-compressed newline-delimited models.dev snapshot source URLs.
pub const INDEX_URL: &str = "https://models.dev/experimental/v2.0/index.json";
pub const PROVIDER_URL_PREFIX: &str = "https://models.dev/experimental/v2.0/providers/";
pub const MAX_INDEX_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PROVIDER_BYTES: usize = 8 * 1024 * 1024;

const DISK_CACHE_LIMIT: usize = 64;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

type DiskCache = Mutex<BTreeMap<PathBuf, (DiskStamp, Arc<ProviderDoc>)>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DiskStamp {
    len: u64,
    modified: Option<SystemTime>,
}

fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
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

fn disk_cache() -> &'static DiskCache {
    static CACHE: OnceLock<DiskCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Cache path of the models.dev provider index.
pub fn index_cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join("models_dev").join("index.json")
}

/// Cache path of one expanded provider shard.
pub fn provider_cache_path(data_dir: &Path, provider_id: &str) -> PathBuf {
    data_dir
        .join("models_dev")
        .join("providers")
        .join(format!("{provider_id}.json"))
}

/// models.dev metadata backed by `<data_dir>/models_dev/` with the bundled
/// seed as offline fallback.
#[derive(Clone)]
pub struct FileModelMetadata {
    data_dir: PathBuf,
}

impl FileModelMetadata {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Load the provider index, preferring a refreshed cached index over the
    /// bundled seed.
    pub fn load_index(&self) -> CatalogIndex {
        let path = index_cache_path(&self.data_dir);
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.len() <= MAX_INDEX_BYTES as u64
            && let Ok(raw) = std::fs::read_to_string(&path)
            && let Ok(index) = serde_json::from_str::<CatalogIndex>(&raw)
            && !index.providers.is_empty()
        {
            return index;
        }
        embedded_index().cloned().unwrap_or_default()
    }

    /// Whether a provider id exists in the bundled seed or the cached
    /// refreshed index or a cached shard.
    pub fn is_provider_known(&self, provider_id: &str) -> bool {
        if !valid_provider_id(provider_id) {
            return false;
        }
        if embedded_index().is_some_and(|index| index.providers.contains_key(provider_id)) {
            return true;
        }
        if provider_cache_path(&self.data_dir, provider_id).is_file() {
            return true;
        }
        let index_path = index_cache_path(&self.data_dir);
        let cached_index = std::fs::metadata(&index_path)
            .ok()
            .filter(|meta| meta.len() <= MAX_INDEX_BYTES as u64)
            .and_then(|_| std::fs::read_to_string(&index_path).ok())
            .and_then(|raw| serde_json::from_str::<CatalogIndex>(&raw).ok());
        cached_index.is_some_and(|index| index.providers.contains_key(provider_id))
    }

    /// Load one provider document, preferring a refreshed cached shard over
    /// the bundled seed.
    pub fn load_provider(&self, provider_id: &str) -> Option<Arc<ProviderDoc>> {
        if !valid_provider_id(provider_id) {
            return None;
        }
        let path = provider_cache_path(&self.data_dir, provider_id);
        if let Ok(meta) = std::fs::metadata(&path) {
            let stamp = DiskStamp {
                len: meta.len(),
                modified: meta.modified().ok(),
            };
            if let Some((cached_stamp, doc)) = lock_or_recover(disk_cache()).get(&path)
                && *cached_stamp == stamp
            {
                return Some(doc.clone());
            }
            if meta.len() <= MAX_PROVIDER_BYTES as u64
                && let Ok(raw) = std::fs::read_to_string(&path)
                && let Ok(doc) = serde_json::from_str::<ProviderDoc>(&raw)
                && doc.id == provider_id
                && !doc.models.is_empty()
            {
                let doc = Arc::new(doc);
                cache_insert(
                    &mut lock_or_recover(disk_cache()),
                    path,
                    (stamp, doc.clone()),
                    DISK_CACHE_LIMIT,
                );
                return Some(doc);
            }
        }
        embedded_provider(provider_id)
    }

    /// Drop a cached provider shard from the in-memory cache after a refresh.
    pub fn evict_provider_cache(&self, provider_id: &str) {
        let path = provider_cache_path(&self.data_dir, provider_id);
        lock_or_recover(disk_cache()).remove(&path);
    }

    /// Fetch the models.dev provider index, cache it, and return the parsed
    /// document.
    pub fn refresh_index(&self) -> Result<CatalogIndex> {
        let bytes = fetch_bounded(INDEX_URL, MAX_INDEX_BYTES)?;
        let index: CatalogIndex = serde_json::from_slice(&bytes)
            .context("models.dev index response was not valid JSON")?;
        if index.providers.is_empty() {
            bail!("models.dev index listed no providers");
        }
        write_atomic(&index_cache_path(&self.data_dir), &bytes)
            .context("caching models.dev provider index")?;
        Ok(index)
    }

    /// Fetch one provider shard, validate it, cache it, and return it.
    pub fn refresh_provider(&self, provider_id: &str) -> Result<ProviderDoc> {
        if !valid_provider_id(provider_id) {
            bail!("invalid models.dev provider id '{provider_id}'");
        }
        let url = format!("{PROVIDER_URL_PREFIX}{provider_id}.json");
        let bytes = fetch_bounded(&url, MAX_PROVIDER_BYTES)?;
        let doc: ProviderDoc = serde_json::from_slice(&bytes)
            .context("models.dev provider response was not valid JSON")?;
        if doc.id != provider_id {
            bail!("models.dev provider response id did not match '{provider_id}'");
        }
        if doc.models.is_empty() {
            bail!("models.dev provider '{provider_id}' has no models");
        }
        write_atomic(&provider_cache_path(&self.data_dir, provider_id), &bytes)
            .context("caching models.dev provider metadata")?;
        self.evict_provider_cache(provider_id);
        Ok(doc)
    }
}

impl ModelMetadata for FileModelMetadata {
    fn index(&self) -> CatalogIndex {
        self.load_index()
    }

    fn provider(&self, provider_id: &str) -> Option<Arc<ProviderDoc>> {
        self.load_provider(provider_id)
    }

    fn provider_known(&self, provider_id: &str) -> bool {
        self.is_provider_known(provider_id)
    }
}

/// Validate a models.dev metadata URL and fetch a bounded body.
fn fetch_bounded(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let url = validate_metadata_url(url)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("building models.dev HTTP client")?;
    let mut response = client
        .get(url)
        .header("Accept", "application/json")
        .header("User-Agent", "hyprrecal-metadata")
        .send()
        .context("requesting models.dev metadata")?;
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        bail!("models.dev response is too large");
    }
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .context("reading models.dev response")?;
    if bytes.len() > max_bytes {
        bail!("models.dev response is too large");
    }
    if !status.is_success() {
        bail!("models.dev returned HTTP {}", status.as_u16());
    }
    Ok(bytes)
}

fn validate_metadata_url(url: &str) -> Result<reqwest::Url> {
    let parsed = reqwest::Url::parse(url).context("invalid models.dev metadata URL")?;
    if parsed.scheme() != "https" {
        bail!("models.dev metadata URL must use https");
    }
    if parsed.host_str() != Some("models.dev") {
        bail!("models.dev metadata URL must use the models.dev host");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("models.dev metadata URL must not contain credentials");
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_urls_are_https_models_dev_without_credentials() {
        assert!(validate_metadata_url(INDEX_URL).is_ok());
        assert!(validate_metadata_url("http://models.dev/x").is_err());
        assert!(validate_metadata_url("https://evil.example/x").is_err());
        assert!(validate_metadata_url("https://user:pass@models.dev/x").is_err());
    }

    #[test]
    fn cached_shard_overrides_bundled_seed() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = provider_cache_path(dir.path(), "openai");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let shard = r#"{
            "id": "openai",
            "name": "OpenAI refreshed",
            "env": ["OPENAI_API_KEY"],
            "models": {
                "future-model": {
                    "id": "future-model",
                    "name": "Future Model",
                    "type": "chat",
                    "api": {
                        "chat-completions": {
                            "base_url": "https://api.openai.com/v1",
                            "sdk": {"aisdk": "@ai-sdk/openai"}
                        }
                    }
                }
            }
        }"#;
        std::fs::write(&path, shard).unwrap();
        let metadata = FileModelMetadata::new(dir.path().to_path_buf());
        let doc = metadata.load_provider("openai").expect("cached provider");
        assert_eq!(doc.name, "OpenAI refreshed");
        assert!(doc.models.contains_key("future-model"));
        metadata.evict_provider_cache("openai");
        std::fs::remove_file(&path).unwrap();
        let doc = metadata.load_provider("openai").expect("bundled provider");
        assert!(doc.models.contains_key("gpt-4o-mini"));
        assert!(!metadata.is_provider_known("../secrets"));
        assert!(metadata.is_provider_known("openai"));
        assert!(!metadata.is_provider_known("not-a-real-provider"));
    }

    #[test]
    fn refresh_provider_rejects_invalid_ids_before_network() {
        let dir = tempfile::TempDir::new().unwrap();
        let metadata = FileModelMetadata::new(dir.path().to_path_buf());
        let err = metadata
            .refresh_provider("../openai")
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid models.dev provider id"), "{err}");
    }
}
