//! models.dev catalog loading, caching, and model selection helpers for the
//! Settings page. Network refreshes run on blocking workers; never call them
//! from the UI thread. The bundled snapshot is the offline fallback.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use crate::daemon::models_dev::{self, CatalogIndex, ProviderDoc};
use crate::daemon::providers::{self, Category, ModelOption};

const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// One provider choice shown in the Settings provider dropdown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderOption {
    pub id: String,
    pub label: String,
    pub api_key_env: String,
}

/// Provider choices per Settings section, including the fixed Local and
/// Custom URL entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderCatalog {
    pub ocr: Vec<ProviderOption>,
    pub embeddings: Vec<ProviderOption>,
    pub llm: Vec<ProviderOption>,
}

impl Default for ProviderCatalog {
    fn default() -> Self {
        Self {
            ocr: fixed_options(Category::Ocr),
            embeddings: fixed_options(Category::Embeddings),
            llm: fixed_options(Category::Llm),
        }
    }
}

// Fixed Local and Custom URL entries stay at the top of each dropdown so
// they remain reachable without scrolling past the full models.dev catalog.

impl ProviderCatalog {
    pub fn options(&self, category: Category) -> &[ProviderOption] {
        match category {
            Category::Ocr => &self.ocr,
            Category::Embeddings => &self.embeddings,
            Category::Llm => &self.llm,
        }
    }

    pub fn find(&self, category: Category, provider: &str) -> Option<&ProviderOption> {
        let provider = providers::normalized_provider(provider);
        self.options(category)
            .iter()
            .find(|option| option.id == provider)
    }
}

fn fixed_options(category: Category) -> Vec<ProviderOption> {
    let mut options = Vec::new();
    if category != Category::Llm {
        options.push(ProviderOption {
            id: "local".to_string(),
            label: "Local".to_string(),
            api_key_env: String::new(),
        });
    }
    options.push(ProviderOption {
        id: providers::CUSTOM_PROVIDER.to_string(),
        label: "Custom URL".to_string(),
        api_key_env: category.custom_key_env().to_string(),
    });
    options
}

/// Models and defaults for one `<section>:<provider>` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SectionModels {
    pub provider: String,
    pub loading: bool,
    pub error: Option<String>,
    pub models: Vec<ModelOption>,
    pub default_model: Option<String>,
    pub dimensions: Option<usize>,
}

/// State of the last models.dev index load or refresh.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CatalogStatus {
    pub loading: bool,
    pub error: Option<String>,
}

/// Provider defaults applied when a provider is selected in Settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderDefaults {
    pub api_key_env: String,
    pub model: Option<String>,
    pub dimensions: Option<usize>,
}

fn catalog_from_index(index: &CatalogIndex) -> ProviderCatalog {
    ProviderCatalog {
        ocr: category_options(index, Category::Ocr),
        embeddings: category_options(index, Category::Embeddings),
        llm: category_options(index, Category::Llm),
    }
}

fn category_options(index: &CatalogIndex, category: Category) -> Vec<ProviderOption> {
    let mut options = Vec::new();
    if category != Category::Llm {
        options.push(ProviderOption {
            id: "local".to_string(),
            label: "Local".to_string(),
            api_key_env: String::new(),
        });
    }
    options.push(ProviderOption {
        id: providers::CUSTOM_PROVIDER.to_string(),
        label: "Custom URL".to_string(),
        api_key_env: category.custom_key_env().to_string(),
    });
    for (id, label) in providers::provider_options(index, category) {
        if id == "local" || providers::is_custom(&id) {
            continue;
        }
        let api_key_env = index
            .providers
            .get(&id)
            .map(|summary| providers::api_key_env_for_provider_env(category, &summary.env))
            .unwrap_or_else(|| category.custom_key_env().to_string());
        options.push(ProviderOption {
            id,
            label,
            api_key_env,
        });
    }
    options
}

/// Load the provider catalog from cached metadata or the bundled snapshot.
pub fn load_catalog(data_dir: &Path) -> ProviderCatalog {
    let index = models_dev::load_index(data_dir);
    catalog_from_index(&index)
}

/// Fetch the models.dev provider index over HTTPS, cache it, and return the
/// updated catalog. On failure the previous cache or bundled snapshot stays
/// active.
pub fn refresh_catalog(data_dir: &Path) -> Result<ProviderCatalog> {
    let bytes = fetch_bounded(models_dev::INDEX_URL, models_dev::MAX_INDEX_BYTES)?;
    let index: CatalogIndex =
        serde_json::from_slice(&bytes).context("models.dev index response was not valid JSON")?;
    if index.providers.is_empty() {
        bail!("models.dev index listed no providers");
    }
    super::private_fs::write_atomic(&models_dev::index_cache_path(data_dir), &bytes)
        .context("caching models.dev provider index")?;
    Ok(catalog_from_index(&index))
}

/// Resolve the draft's provider id with the section default: `local` for OCR
/// and embeddings, `http` for the LLM, and `custom` canonicalized to `http`.
pub fn draft_provider(category: Category, section: &Value) -> String {
    let raw = section
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if raw.is_empty() {
        return if category == Category::Llm {
            providers::CUSTOM_PROVIDER
        } else {
            "local"
        }
        .to_string();
    }
    providers::normalized_provider(raw).to_string()
}

fn embedding_dimensions(
    category: Category,
    default_model: Option<&str>,
    models: &[ModelOption],
) -> Option<usize> {
    if category != Category::Embeddings {
        return None;
    }
    let default_model = default_model?;
    models
        .iter()
        .find(|model| model.id == default_model)
        .and_then(|model| model.output)
        .and_then(|output| usize::try_from(output).ok())
}

/// Load cached or bundled models.dev metadata for one provider section.
pub fn load_models(
    category: Category,
    provider_id: &str,
    data_dir: &Path,
) -> Result<SectionModels> {
    let provider = providers::normalized_provider(provider_id);
    if provider == "local" {
        bail!("local models use the built-in catalog");
    }
    if providers::is_custom(provider) {
        return Ok(SectionModels {
            provider: provider.to_string(),
            ..SectionModels::default()
        });
    }
    let models = providers::provider_models(category, provider, data_dir)?;
    if models.is_empty() {
        bail!(
            "models.dev metadata for provider '{provider}' has no supported {} models",
            category.label()
        );
    }
    let default_model = providers::default_model(category, provider, data_dir);
    let dimensions = embedding_dimensions(category, default_model.as_deref(), &models);
    Ok(SectionModels {
        provider: provider.to_string(),
        loading: false,
        error: None,
        models,
        default_model,
        dimensions,
    })
}

/// Fetch one provider shard from models.dev over HTTPS, cache it, and return
/// its models and defaults.
pub fn refresh_models(
    category: Category,
    provider_id: &str,
    data_dir: &Path,
) -> Result<SectionModels> {
    let provider = providers::normalized_provider(provider_id);
    if provider == "local" {
        bail!("local models use the built-in catalog");
    }
    if providers::is_custom(provider) {
        return load_models(category, provider, data_dir);
    }
    if !models_dev::valid_provider_id(provider) {
        bail!("invalid models.dev provider id '{provider}'");
    }
    let url = format!("{}{provider}.json", models_dev::PROVIDER_URL_PREFIX);
    let bytes = fetch_bounded(&url, models_dev::MAX_PROVIDER_BYTES)?;
    let doc: ProviderDoc = serde_json::from_slice(&bytes)
        .context("models.dev provider response was not valid JSON")?;
    if doc.id != provider {
        bail!("models.dev provider response id did not match '{provider}'");
    }
    if doc.models.is_empty() {
        bail!("models.dev provider '{provider}' has no models");
    }
    super::private_fs::write_atomic(&models_dev::provider_cache_path(data_dir, provider), &bytes)
        .context("caching models.dev provider metadata")?;
    models_dev::evict_provider_cache(data_dir, provider);
    load_models(category, provider, data_dir)
}

/// Compute API-key env, default model, and embedding dimensions for a provider.
pub fn provider_defaults(
    category: Category,
    provider_id: &str,
    data_dir: &Path,
) -> Result<ProviderDefaults> {
    let provider = providers::normalized_provider(provider_id);
    if provider == "local" {
        return Ok(ProviderDefaults::default());
    }
    if providers::is_custom(provider) {
        return Ok(ProviderDefaults {
            api_key_env: category.custom_key_env().to_string(),
            ..ProviderDefaults::default()
        });
    }
    let api_key_env = providers::default_api_key_env(category, provider);
    let model = providers::default_model(category, provider, data_dir);
    let dimensions = if category == Category::Embeddings {
        model
            .as_deref()
            .and_then(|id| providers::model_option(category, provider, id, data_dir))
            .and_then(|option| option.output)
            .and_then(|output| usize::try_from(output).ok())
    } else {
        None
    };
    Ok(ProviderDefaults {
        api_key_env,
        model,
        dimensions,
    })
}

/// Merge catalog models with the currently configured model id.
pub fn merge_models(models: Vec<ModelOption>, current: &str) -> Vec<ModelOption> {
    let mut out: Vec<ModelOption> = Vec::new();
    for model in models {
        if !model.id.trim().is_empty() && !out.iter().any(|existing| existing.id == model.id) {
            out.push(model);
        }
    }
    let current = current.trim();
    if !current.is_empty() && !out.iter().any(|existing| existing.id == current) {
        out.push(ModelOption {
            id: current.to_string(),
            label: current.to_string(),
            vision: false,
            tools: false,
            context: None,
            output: None,
            release_date: None,
            status: None,
        });
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hyprrecal-backend-providers-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn merge_models_dedupes_and_keeps_the_configured_model() {
        let catalog = vec![
            ModelOption {
                id: "a".into(),
                label: "A".into(),
                vision: false,
                tools: false,
                context: None,
                output: None,
                release_date: None,
                status: None,
            },
            ModelOption {
                id: "a".into(),
                label: "A duplicate".into(),
                vision: false,
                tools: false,
                context: None,
                output: None,
                release_date: None,
                status: None,
            },
        ];
        let merged = merge_models(catalog, "custom-model");
        assert_eq!(
            merged
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "custom-model"]
        );
        assert_eq!(merged[0].label, "A");
    }

    #[test]
    fn provider_catalog_includes_fixed_entries_and_models_dev_envs() {
        let data_dir = temp_dir("catalog");
        let catalog = load_catalog(&data_dir);
        let ocr = catalog.options(Category::Ocr);
        assert_eq!(ocr.first().unwrap().id, "local");
        assert_eq!(ocr.get(1).unwrap().id, "http");
        assert_eq!(ocr.get(1).unwrap().label, "Custom URL");
        assert_eq!(ocr.get(1).unwrap().api_key_env, "HYPRRECAL_OCR_API_KEY");
        assert!(
            ocr.iter()
                .any(|option| option.id == "mistral" && option.api_key_env == "MISTRAL_API_KEY")
        );
        let llm = catalog.options(Category::Llm);
        assert!(!llm.iter().any(|option| option.id == "local"));
        assert!(llm.iter().any(|option| {
            option.id == "openrouter" && option.api_key_env == "OPENROUTER_API_KEY"
        }));
        assert!(
            llm.iter()
                .any(|option| option.id == "google" && option.api_key_env == "GEMINI_API_KEY")
        );
        assert_eq!(llm.first().unwrap().id, "http");
        assert_eq!(catalog.find(Category::Llm, "custom").unwrap().id, "http");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn load_models_returns_models_dev_metadata_and_dimensions() {
        let data_dir = temp_dir("models");
        let snapshot = load_models(Category::Embeddings, "openai", &data_dir).unwrap();
        assert_eq!(snapshot.provider, "openai");
        assert_eq!(
            snapshot.default_model.as_deref(),
            Some("text-embedding-3-small")
        );
        assert_eq!(snapshot.dimensions, Some(1536));
        assert!(
            snapshot
                .models
                .iter()
                .any(|model| model.id == "text-embedding-3-small")
        );
        assert!(
            snapshot
                .models
                .iter()
                .all(|model| model.id != "gpt-4o-mini")
        );
        assert!(snapshot.error.is_none());
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn local_and_custom_providers_do_not_use_models_dev_lists() {
        let data_dir = temp_dir("fixed");
        let error = load_models(Category::Ocr, "local", &data_dir)
            .unwrap_err()
            .to_string();
        assert!(error.contains("local"), "{error}");
        let custom = load_models(Category::Llm, "http", &data_dir).unwrap();
        assert!(custom.models.is_empty());
        assert!(custom.default_model.is_none());
        let defaults = provider_defaults(Category::Ocr, "custom", &data_dir).unwrap();
        assert_eq!(defaults.api_key_env, "HYPRRECAL_OCR_API_KEY");
        assert!(defaults.model.is_none());
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn cached_provider_shard_overrides_the_bundled_seed() {
        let data_dir = temp_dir("cached");
        let path = models_dev::provider_cache_path(&data_dir, "acme");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let shard = serde_json::to_string(&json!({
            "id": "acme",
            "name": "Acme",
            "env": ["ACME_API_KEY"],
            "models": {
                "sample": {
                    "id": "sample",
                    "name": "Sample Model",
                    "type": "chat",
                    "release_date": "2026-01-01",
                    "modalities": {"input": ["text", "image/png"]},
                    "capabilities": {"tools": {"supported": true}},
                    "limit": {"context": 1000, "output": 100},
                    "api": {
                        "chat-completions": {
                            "base_url": "https://example.test/v1",
                            "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
                        }
                    }
                }
            }
        }))
        .unwrap();
        std::fs::write(&path, shard).unwrap();
        models_dev::evict_provider_cache(&data_dir, "acme");
        let snapshot = load_models(Category::Llm, "acme", &data_dir).unwrap();
        assert_eq!(snapshot.models.len(), 1);
        assert_eq!(snapshot.models[0].id, "sample");
        assert!(snapshot.models[0].vision);
        assert!(snapshot.models[0].tools);
        assert_eq!(snapshot.default_model.as_deref(), Some("sample"));
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn metadata_urls_are_https_models_dev_only() {
        assert!(validate_metadata_url(models_dev::INDEX_URL).is_ok());
        assert!(validate_metadata_url("http://models.dev/experimental/v2.0/index.json").is_err());
        assert!(validate_metadata_url("https://evil.example/index.json").is_err());
        assert!(validate_metadata_url("https://user:pass@models.dev/index.json").is_err());
    }

    #[test]
    fn refresh_models_rejects_invalid_provider_ids_before_network() {
        let data_dir = temp_dir("invalid");
        let error = refresh_models(Category::Llm, "../openai", &data_dir)
            .unwrap_err()
            .to_string();
        assert!(error.contains("invalid models.dev provider id"), "{error}");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn draft_provider_maps_aliases_and_section_defaults() {
        assert_eq!(
            draft_provider(Category::Ocr, &json!({"provider": "custom"})),
            "http"
        );
        assert_eq!(
            draft_provider(Category::Embeddings, &json!({"provider": ""})),
            "local"
        );
        assert_eq!(draft_provider(Category::Llm, &json!({})), "http");
    }
}
