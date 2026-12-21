//! models.dev-backed provider resolution and wire-format translation.
//!
//! Provider and model metadata comes from models.dev. The bundled seed works
//! offline; refreshed provider shards and the provider index live under the
//! data directory. Built-in providers choose a supported wire format from each
//! model's models.dev `api` map. Custom URLs stay on the legacy `http`
//! provider contract:
//!
//! - OCR: POST `{image_base64, model, language}` to `ocr.endpoint`.
//! - Embeddings: OpenAI-compatible `/embeddings` body at
//!   `embeddings.endpoint`.
//! - LLM: OpenAI-compatible chat completions at `llm.endpoint`.
//!
//! Responses are normalized to the internal OpenAI-shaped `Value` contract
//! (`choices[0].message` for chat), so daemon jobs and GUI chat share one
//! parser path.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::daemon::config::{EmbeddingsConfig, LlmConfig, OcrConfig};
use crate::daemon::models_dev::{
    ApiEndpoint, CatalogIndex, ModelMeta, ProviderDoc, embedded_index, embedded_provider,
    valid_provider_id,
};
use crate::daemon::ports::ModelMetadata;

/// Bundled-seed-only metadata used by pure config validation and tests.
/// The daemon composition root injects the file-backed metadata adapter.
pub struct EmbeddedCatalog;

impl ModelMetadata for EmbeddedCatalog {
    fn index(&self) -> CatalogIndex {
        embedded_index().cloned().unwrap_or_default()
    }

    fn provider(&self, provider_id: &str) -> Option<Arc<ProviderDoc>> {
        if !valid_provider_id(provider_id) {
            return None;
        }
        embedded_provider(provider_id)
    }

    fn provider_known(&self, provider_id: &str) -> bool {
        valid_provider_id(provider_id)
            && (embedded_index().is_some_and(|index| index.providers.contains_key(provider_id))
                || embedded_provider(provider_id).is_some())
    }
}

pub const CUSTOM_PROVIDER: &str = "http";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Ocr,
    Embeddings,
    Llm,
}

impl Category {
    pub fn key(self) -> &'static str {
        match self {
            Category::Ocr => "ocr",
            Category::Embeddings => "embeddings",
            Category::Llm => "llm",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "ocr" => Some(Category::Ocr),
            "embeddings" => Some(Category::Embeddings),
            "llm" => Some(Category::Llm),
            _ => None,
        }
    }

    pub fn custom_key_env(self) -> &'static str {
        match self {
            Category::Ocr => "HYPRRECAL_OCR_API_KEY",
            Category::Embeddings => "HYPRRECAL_EMBEDDING_API_KEY",
            Category::Llm => "HYPRRECAL_LLM_API_KEY",
        }
    }

    fn index_type(self) -> &'static str {
        match self {
            Category::Ocr | Category::Llm => "chat",
            Category::Embeddings => "embedding",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Category::Ocr => "OCR",
            Category::Embeddings => "embedding",
            Category::Llm => "chat",
        }
    }
}

/// Wire dialect used for a request and response pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireStyle {
    OpenAiChat,
    AnthropicChat,
    GeminiChat,
    MistralOcr,
    CustomOcr,
    OpenAiEmbeddings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthStyle {
    Bearer,
    ApiKey,
    Anthropic,
    Google,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    pub vision: bool,
    pub tools: bool,
    pub context: Option<u64>,
    pub output: Option<u64>,
    pub release_date: Option<String>,
    pub status: Option<String>,
}

impl ModelOption {
    fn from_meta(id: &str, meta: &ModelMeta) -> Self {
        Self {
            id: id.to_string(),
            label: meta.display_name(id).to_string(),
            vision: meta.is_vision(),
            tools: meta.supports_tools(),
            context: meta.context(),
            output: meta.output(),
            release_date: meta.release_date.clone(),
            status: meta.status.clone(),
        }
    }
}

pub fn is_custom(provider: &str) -> bool {
    matches!(provider.trim(), "http" | "custom")
}

pub fn normalized_provider(provider: &str) -> &str {
    let trimmed = provider.trim();
    if trimmed.is_empty() || trimmed == "custom" {
        CUSTOM_PROVIDER
    } else {
        trimmed
    }
}

const OPENAI_CHAT_SDKS: &[&str] = &[
    "",
    "@ai-sdk/openai-compatible",
    "@ai-sdk/openai",
    "@openrouter/ai-sdk-provider",
    "@ai-sdk/deepinfra",
    "@ai-sdk/groq",
    "@ai-sdk/xai",
    "@ai-sdk/togetherai",
    "@ai-sdk/mistral",
    "@ai-sdk/cerebras",
    "@ai-sdk/perplexity",
    "@ai-sdk/gateway",
    "@aihubmix/ai-sdk-provider",
    "venice-ai-sdk-provider",
    "@qvac/ai-sdk-provider",
    "@saladtechnologies-oss/ai-sdk-provider",
    "merge-gateway-ai-sdk-provider",
    "@ai-sdk/azure",
];

const EMBEDDING_SDKS: &[&str] = &[
    "@ai-sdk/openai-compatible",
    "@ai-sdk/openai",
    "@openrouter/ai-sdk-provider",
    "@ai-sdk/deepinfra",
    "@ai-sdk/mistral",
    "@ai-sdk/azure",
];

fn sdk_allowed(sdk: &str, allowed: &[&str]) -> bool {
    allowed.contains(&sdk)
}

fn openai_chat_endpoint(meta: &ModelMeta) -> Option<&ApiEndpoint> {
    meta.api.get("chat-completions").filter(|endpoint| {
        !endpoint.base_url().is_empty() && sdk_allowed(endpoint.sdk(), OPENAI_CHAT_SDKS)
    })
}

fn anthropic_endpoint(meta: &ModelMeta) -> Option<&ApiEndpoint> {
    meta.api
        .get("messages")
        .filter(|endpoint| !endpoint.base_url().is_empty() && endpoint.sdk() == "@ai-sdk/anthropic")
}

fn google_endpoint(meta: &ModelMeta) -> Option<&ApiEndpoint> {
    meta.api
        .get("generate-content")
        .filter(|endpoint| !endpoint.base_url().is_empty() && endpoint.sdk() == "@ai-sdk/google")
}

fn mistral_ocr_endpoint(meta: &ModelMeta) -> Option<&ApiEndpoint> {
    meta.api.get("ocr").filter(|endpoint| {
        endpoint
            .base_url()
            .trim_end_matches('/')
            .starts_with("https://api.mistral.ai/")
            && endpoint.path().is_none()
    })
}

fn embeddings_endpoint(meta: &ModelMeta) -> Option<&ApiEndpoint> {
    meta.api.get("embeddings").filter(|endpoint| {
        !endpoint.base_url().is_empty() && sdk_allowed(endpoint.sdk(), EMBEDDING_SDKS)
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EndpointChoice {
    style: WireStyle,
    base_url: String,
    sdk: String,
}

fn choice(style: WireStyle, endpoint: &ApiEndpoint) -> EndpointChoice {
    EndpointChoice {
        style,
        base_url: endpoint.base_url().to_string(),
        sdk: endpoint.sdk().to_string(),
    }
}

fn chat_choice(provider_id: &str, meta: &ModelMeta) -> Option<EndpointChoice> {
    let openai = openai_chat_endpoint(meta);
    let anthropic = anthropic_endpoint(meta);
    let google = google_endpoint(meta);
    if openai.is_none() && anthropic.is_none() && google.is_none() {
        return None;
    }
    if provider_id == "anthropic"
        && let Some(endpoint) = anthropic
    {
        return Some(choice(WireStyle::AnthropicChat, endpoint));
    }
    if provider_id == "google"
        && let Some(endpoint) = google
    {
        return Some(choice(WireStyle::GeminiChat, endpoint));
    }
    if let Some(endpoint) = openai {
        return Some(choice(WireStyle::OpenAiChat, endpoint));
    }
    if let Some(endpoint) = anthropic {
        return Some(choice(WireStyle::AnthropicChat, endpoint));
    }
    google.map(|endpoint| choice(WireStyle::GeminiChat, endpoint))
}

fn embedding_choice(meta: &ModelMeta) -> Option<EndpointChoice> {
    embeddings_endpoint(meta).map(|endpoint| choice(WireStyle::OpenAiEmbeddings, endpoint))
}

fn ocr_choice(provider_id: &str, meta: &ModelMeta) -> Option<EndpointChoice> {
    if meta.kind != "chat" {
        return None;
    }
    if let Some(endpoint) = mistral_ocr_endpoint(meta) {
        return Some(choice(WireStyle::MistralOcr, endpoint));
    }
    if !meta.is_vision() {
        return None;
    }
    chat_choice(provider_id, meta)
}

fn category_choice(
    category: Category,
    provider_id: &str,
    meta: &ModelMeta,
) -> Option<EndpointChoice> {
    match category {
        Category::Llm => (meta.kind == "chat")
            .then(|| chat_choice(provider_id, meta))
            .flatten(),
        Category::Embeddings => (meta.kind == "embedding")
            .then(|| embedding_choice(meta))
            .flatten(),
        Category::Ocr => ocr_choice(provider_id, meta),
    }
}

pub fn model_supports(category: Category, provider_id: &str, meta: &ModelMeta) -> bool {
    category_choice(category, provider_id, meta).is_some()
}

fn auth_for(style: WireStyle, sdk: &str) -> AuthStyle {
    match style {
        WireStyle::AnthropicChat => AuthStyle::Anthropic,
        WireStyle::GeminiChat => AuthStyle::Google,
        _ if sdk == "@ai-sdk/azure" => AuthStyle::ApiKey,
        _ => AuthStyle::Bearer,
    }
}

fn append_url_path(base_url: &str, suffix: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with(suffix) {
        base.to_string()
    } else {
        format!("{base}{suffix}")
    }
}

fn gemini_model_id(model: &str) -> &str {
    model.trim().strip_prefix("models/").unwrap_or(model.trim())
}

fn expand_base_url(raw: &str) -> Result<String> {
    let mut url = raw.trim().to_string();
    while let Some(start) = url.find("${") {
        let rest = &url[start + 2..];
        let Some(end) = rest.find('}') else {
            bail!("invalid models.dev base URL template");
        };
        let variable = rest[..end].trim();
        if variable.is_empty()
            || !variable
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            bail!("invalid environment variable in models.dev base URL template");
        }
        let value = std::env::var(variable)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .with_context(|| {
                format!("models.dev provider base URL requires environment variable {variable}")
            })?;
        url.replace_range(start..start + 2 + end + 1, &value);
    }
    if url.is_empty() {
        bail!("models.dev provider has no API base URL");
    }
    Ok(url)
}

fn resolve_url(choice: &EndpointChoice, model_id: &str) -> Result<String> {
    let base = expand_base_url(&choice.base_url)?;
    match choice.style {
        WireStyle::OpenAiChat => Ok(append_url_path(&base, "/chat/completions")),
        WireStyle::AnthropicChat => Ok(append_url_path(&base, "/messages")),
        WireStyle::GeminiChat => Ok(format!(
            "{}/models/{}:generateContent",
            base.trim_end_matches('/'),
            gemini_model_id(model_id)
        )),
        WireStyle::MistralOcr => Ok(append_url_path(&base, "/ocr")),
        WireStyle::OpenAiEmbeddings => Ok(append_url_path(&base, "/embeddings")),
        WireStyle::CustomOcr => Ok(base),
    }
}

fn provider_headers(
    style: WireStyle,
    auth: AuthStyle,
    key: Option<&str>,
    with_content_type: bool,
) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    if with_content_type {
        headers.push(("Content-Type".to_string(), "application/json".to_string()));
    }
    if style == WireStyle::AnthropicChat {
        headers.push(("anthropic-version".to_string(), "2023-06-01".to_string()));
    }
    let Some(key) = key.map(str::trim).filter(|key| !key.is_empty()) else {
        return headers;
    };
    match auth {
        AuthStyle::Bearer => {
            headers.push(("Authorization".to_string(), format!("Bearer {key}")));
        }
        AuthStyle::ApiKey => {
            headers.push(("api-key".to_string(), key.to_string()));
        }
        AuthStyle::Anthropic => {
            headers.push(("x-api-key".to_string(), key.to_string()));
        }
        AuthStyle::Google => {
            headers.push(("x-goog-api-key".to_string(), key.to_string()));
        }
    }
    headers
}

pub fn provider_supports_category(
    category: Category,
    provider_id: &str,
    metadata: &dyn ModelMetadata,
) -> bool {
    let provider_id = normalized_provider(provider_id);
    if is_custom(provider_id) {
        return true;
    }
    let index = metadata.index();
    if let Some(summary) = index.providers.get(provider_id) {
        return summary
            .types
            .iter()
            .any(|kind| kind == category.index_type());
    }
    metadata.provider(provider_id).is_some_and(|doc| {
        doc.models
            .iter()
            .any(|(_, meta)| model_supports(category, provider_id, meta))
            && !doc.models.is_empty()
    })
}

pub fn is_valid_provider(
    category: Category,
    provider_id: &str,
    metadata: &dyn ModelMetadata,
) -> bool {
    let provider_id = normalized_provider(provider_id);
    match category {
        Category::Ocr | Category::Embeddings => {
            provider_id == "local"
                || is_custom(provider_id)
                || (metadata.provider_known(provider_id)
                    && provider_supports_category(category, provider_id, metadata))
        }
        Category::Llm => {
            is_custom(provider_id)
                || (metadata.provider_known(provider_id)
                    && provider_supports_category(category, provider_id, metadata))
        }
    }
}

pub fn provider_options(index: &CatalogIndex, category: Category) -> Vec<(String, String)> {
    let kind = category.index_type();
    let mut options: Vec<(String, String)> = index
        .providers
        .iter()
        .filter(|(id, summary)| {
            valid_provider_id(id) && summary.types.iter().any(|candidate| candidate == kind)
        })
        .map(|(id, summary)| {
            let label = summary.name.trim();
            (
                id.clone(),
                if label.is_empty() {
                    id.clone()
                } else {
                    label.to_string()
                },
            )
        })
        .collect();
    options.sort_by(|a, b| {
        a.1.to_ascii_lowercase()
            .cmp(&b.1.to_ascii_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });
    options
}

fn preferred_api_key_env(env: &[String]) -> Option<String> {
    for preferred in ["GEMINI_API_KEY", "AZURE_API_KEY"] {
        if env.iter().any(|name| name == preferred) {
            return Some(preferred.to_string());
        }
    }
    env.iter()
        .map(|name| name.trim())
        .find(|name| !name.is_empty())
        .map(str::to_string)
}

/// Choose the API-key env var for a models.dev provider environment list,
/// falling back to the custom provider's env var.
pub fn api_key_env_for_provider_env(category: Category, env: &[String]) -> String {
    preferred_api_key_env(env).unwrap_or_else(|| category.custom_key_env().to_string())
}

pub fn default_api_key_env(
    category: Category,
    provider_id: &str,
    metadata: &dyn ModelMetadata,
) -> String {
    let provider_id = normalized_provider(provider_id);
    if !is_custom(provider_id) && provider_id != "local" {
        let index = metadata.index();
        if let Some(summary) = index.providers.get(provider_id)
            && let Some(env) = preferred_api_key_env(&summary.env)
        {
            return env;
        }
        if let Some(doc) = metadata.provider(provider_id)
            && let Some(env) = preferred_api_key_env(&doc.env)
        {
            return env;
        }
    }
    category.custom_key_env().to_string()
}

fn stable(model: &ModelMeta) -> bool {
    !matches!(
        model.status.as_deref(),
        Some("deprecated" | "beta" | "alpha")
    )
}

fn penalized_model_id(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower.contains(":free") || lower.contains("-spot") || lower.contains("/routers/")
}

fn supported_models<'a>(
    category: Category,
    provider_id: &str,
    doc: &'a ProviderDoc,
) -> Vec<(&'a str, &'a ModelMeta)> {
    doc.models
        .iter()
        .filter(|(_, meta)| model_supports(category, provider_id, meta))
        .map(|(id, meta)| (id.as_str(), meta))
        .collect()
}

pub fn default_model_from_doc(
    category: Category,
    provider_id: &str,
    doc: &ProviderDoc,
) -> Option<String> {
    if category == Category::Llm
        && provider_id == "openrouter"
        && doc
            .models
            .get("openrouter/auto")
            .is_some_and(|meta| model_supports(category, provider_id, meta))
    {
        return Some("openrouter/auto".to_string());
    }
    let all = supported_models(category, provider_id, doc);
    if all.is_empty() {
        return None;
    }
    let mut stable_models: Vec<(&str, &ModelMeta)> = all
        .iter()
        .copied()
        .filter(|(_, meta)| stable(meta))
        .collect();
    if stable_models.is_empty() {
        stable_models = all;
    }
    if category == Category::Ocr {
        let dedicated: Vec<(&str, &ModelMeta)> = stable_models
            .iter()
            .copied()
            .filter(|(_, meta)| mistral_ocr_endpoint(meta).is_some())
            .collect();
        if !dedicated.is_empty() {
            stable_models = dedicated;
        }
    }
    match category {
        Category::Embeddings => stable_models.sort_by(|a, b| {
            let date_a = a.1.release_date.as_deref().unwrap_or("");
            let date_b = b.1.release_date.as_deref().unwrap_or("");
            date_b
                .cmp(date_a)
                .then_with(|| {
                    a.1.output()
                        .unwrap_or(u64::MAX)
                        .cmp(&b.1.output().unwrap_or(u64::MAX))
                })
                .then_with(|| a.0.cmp(b.0))
        }),
        Category::Llm | Category::Ocr => stable_models.sort_by(|a, b| {
            let penalized_a = penalized_model_id(a.0);
            let penalized_b = penalized_model_id(b.0);
            let date_a = a.1.release_date.as_deref().unwrap_or("");
            let date_b = b.1.release_date.as_deref().unwrap_or("");
            penalized_a
                .cmp(&penalized_b)
                .then_with(|| b.1.supports_tools().cmp(&a.1.supports_tools()))
                .then_with(|| date_b.cmp(date_a))
                .then_with(|| a.0.cmp(b.0))
        }),
    }
    stable_models.first().map(|(id, _)| (*id).to_string())
}

pub fn default_model(
    category: Category,
    provider_id: &str,
    metadata: &dyn ModelMetadata,
) -> Option<String> {
    let provider_id = normalized_provider(provider_id);
    if is_custom(provider_id) || provider_id == "local" {
        return None;
    }
    let doc = metadata.provider(provider_id)?;
    default_model_from_doc(category, provider_id, &doc)
}

pub fn provider_models(
    category: Category,
    provider_id: &str,
    metadata: &dyn ModelMetadata,
) -> Result<Vec<ModelOption>> {
    let provider_id = normalized_provider(provider_id);
    if provider_id == "local" {
        bail!("local models use the built-in catalog");
    }
    if is_custom(provider_id) {
        return Ok(Vec::new());
    }
    let doc = metadata.provider(provider_id).with_context(|| {
        format!(
            "no models.dev metadata cached for provider '{provider_id}'; refresh models.dev metadata in Settings"
        )
    })?;
    let mut options: Vec<ModelOption> = supported_models(category, provider_id, &doc)
        .into_iter()
        .map(|(id, meta)| ModelOption::from_meta(id, meta))
        .collect();
    options.sort_by(|a, b| {
        a.label
            .to_ascii_lowercase()
            .cmp(&b.label.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(options)
}

pub fn model_option(
    category: Category,
    provider_id: &str,
    model_id: &str,
    metadata: &dyn ModelMetadata,
) -> Option<ModelOption> {
    let provider_id = normalized_provider(provider_id);
    if is_custom(provider_id) || provider_id == "local" {
        return None;
    }
    let doc = metadata.provider(provider_id)?;
    let meta = doc.models.get(model_id)?;
    model_supports(category, provider_id, meta).then(|| ModelOption::from_meta(model_id, meta))
}

pub fn llm_configured(cfg: &LlmConfig, metadata: &dyn ModelMetadata) -> bool {
    let provider = normalized_provider(&cfg.provider);
    if is_custom(provider) {
        !cfg.endpoint.trim().is_empty()
    } else {
        is_valid_provider(Category::Llm, provider, metadata)
    }
}

fn resolve_builtin_endpoint(
    category: Category,
    provider_id: &str,
    configured_model: &str,
    metadata: &dyn ModelMetadata,
) -> Result<(String, EndpointChoice)> {
    let doc = metadata.provider(provider_id).with_context(|| {
        format!(
            "no models.dev metadata cached for provider '{provider_id}'; refresh models.dev metadata in Settings"
        )
    })?;
    resolve_endpoint_from_doc(category, provider_id, configured_model, &doc)
}

fn resolve_endpoint_from_doc(
    category: Category,
    provider_id: &str,
    configured_model: &str,
    doc: &ProviderDoc,
) -> Result<(String, EndpointChoice)> {
    let configured_model = configured_model.trim();
    let requested = if configured_model.is_empty() {
        default_model_from_doc(category, provider_id, doc).with_context(|| {
            format!(
                "models.dev metadata for provider '{provider_id}' has no supported {} models",
                category.label()
            )
        })?
    } else {
        configured_model.to_string()
    };
    if let Some(meta) = doc.models.get(&requested) {
        let choice = category_choice(category, provider_id, meta).with_context(|| {
            format!(
                "model '{requested}' on provider '{provider_id}' does not support {} through a supported models.dev API",
                category.label()
            )
        })?;
        return Ok((requested, choice));
    }
    // A manual model id not in models.dev uses the provider's default wire
    // contract for the category so newer provider models still work.
    let fallback_id = default_model_from_doc(category, provider_id, doc).with_context(|| {
        format!(
            "models.dev metadata for provider '{provider_id}' has no supported {} models",
            category.label()
        )
    })?;
    let fallback_meta = doc.models.get(&fallback_id).with_context(|| {
        format!("models.dev default model '{fallback_id}' is missing from provider '{provider_id}'")
    })?;
    let choice = category_choice(category, provider_id, fallback_meta).with_context(|| {
        format!(
            "models.dev metadata for provider '{provider_id}' has no supported {} endpoints",
            category.label()
        )
    })?;
    Ok((requested, choice))
}

#[derive(Clone, Debug, PartialEq)]
pub struct RequestSpec {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
    pub wire: WireStyle,
}

fn content_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn parse_arguments(raw: &Value) -> Value {
    match raw {
        Value::String(text) => serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!({})),
        Value::Object(_) => raw.clone(),
        _ => json!({}),
    }
}

fn openai_tool_function(tool: &Value) -> Option<&Value> {
    Some(tool.get("function").unwrap_or(tool)).filter(|value| {
        value
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| !name.is_empty())
    })
}

fn anthropic_chat_payload(cfg: &LlmConfig, messages: &[Value], tools: &[Value]) -> Result<Value> {
    let mut system_parts = Vec::new();
    let mut out: Vec<Value> = Vec::new();
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user");
        match role {
            "system" => {
                let text = content_text(message);
                if !text.trim().is_empty() {
                    system_parts.push(text);
                }
            }
            "user" => push_anthropic_block(
                &mut out,
                "user",
                json!({"type": "text", "text": content_text(message)}),
            ),
            "assistant" => {
                let mut blocks = Vec::new();
                let text = content_text(message);
                if !text.trim().is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                for call in message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                {
                    let Some(function) = call.get("function") else {
                        continue;
                    };
                    let Some(name) = function.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = call.get("id").and_then(Value::as_str).unwrap_or("call_0");
                    let input = function
                        .get("arguments")
                        .map(parse_arguments)
                        .unwrap_or_else(|| json!({}));
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": input,
                    }));
                }
                if !blocks.is_empty() {
                    push_anthropic_blocks(&mut out, "assistant", blocks);
                }
            }
            "tool" => {
                let id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "content": content_text(message),
                });
                push_anthropic_block(&mut out, "user", block);
            }
            _ => push_anthropic_block(
                &mut out,
                "user",
                json!({"type": "text", "text": content_text(message)}),
            ),
        }
    }
    let mut payload = json!({
        "model": cfg.model,
        "max_tokens": cfg.max_tokens.max(1),
        "temperature": cfg.temperature,
        "messages": out,
    });
    if !system_parts.is_empty() {
        payload["system"] = Value::String(system_parts.join("\n\n"));
    }
    let definitions: Vec<Value> = tools
        .iter()
        .filter_map(|tool| {
            let function = openai_tool_function(tool)?;
            Some(json!({
                "name": function.get("name").and_then(Value::as_str).unwrap_or(""),
                "description": function.get("description").and_then(Value::as_str).unwrap_or(""),
                "input_schema": function.get("parameters").cloned().unwrap_or_else(|| {
                    json!({"type": "object", "properties": {}})
                }),
            }))
        })
        .collect();
    if !definitions.is_empty() {
        payload["tools"] = Value::Array(definitions);
    }
    Ok(payload)
}

fn push_anthropic_block(out: &mut Vec<Value>, role: &str, block: Value) {
    push_anthropic_blocks(out, role, vec![block]);
}

fn push_anthropic_blocks(out: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
    if let Some(last) = out.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(content) = last.get_mut("content").and_then(Value::as_array_mut)
    {
        content.extend(blocks);
        return;
    }
    out.push(json!({"role": role, "content": blocks}));
}

fn gemini_chat_payload(cfg: &LlmConfig, messages: &[Value], tools: &[Value]) -> Result<Value> {
    let mut system_parts = Vec::new();
    let mut contents: Vec<Value> = Vec::new();
    let mut call_names: HashMap<String, String> = HashMap::new();
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user");
        match role {
            "system" => {
                let text = content_text(message);
                if !text.trim().is_empty() {
                    system_parts.push(text);
                }
            }
            "assistant" => {
                let mut parts = Vec::new();
                let text = content_text(message);
                if !text.trim().is_empty() {
                    parts.push(json!({"text": text}));
                }
                for call in message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                {
                    let Some(function) = call.get("function") else {
                        continue;
                    };
                    let Some(name) = function.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = call.get("id").and_then(Value::as_str).unwrap_or("");
                    if !id.is_empty() {
                        call_names.insert(id.to_string(), name.to_string());
                    }
                    let args = function
                        .get("arguments")
                        .map(parse_arguments)
                        .unwrap_or_else(|| json!({}));
                    parts.push(json!({"functionCall": {"name": name, "args": args}}));
                }
                if !parts.is_empty() {
                    push_gemini_content(&mut contents, "model", parts);
                }
            }
            "tool" => {
                let id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let name = call_names
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| id.to_string());
                push_gemini_content(
                    &mut contents,
                    "user",
                    vec![json!({
                        "functionResponse": {
                            "name": name,
                            "response": {"result": content_text(message)},
                        }
                    })],
                );
            }
            _ => {
                let text = content_text(message);
                if !text.is_empty() {
                    push_gemini_content(&mut contents, "user", vec![json!({"text": text})]);
                }
            }
        }
    }
    let mut payload = json!({
        "contents": contents,
        "generationConfig": {
            "maxOutputTokens": cfg.max_tokens.max(1),
            "temperature": cfg.temperature,
        },
    });
    if !system_parts.is_empty() {
        payload["systemInstruction"] = json!({"parts": [{"text": system_parts.join("\n\n")}]});
    }
    let declarations: Vec<Value> = tools
        .iter()
        .filter_map(|tool| {
            let function = openai_tool_function(tool)?;
            Some(json!({
                "name": function.get("name").and_then(Value::as_str).unwrap_or(""),
                "description": function.get("description").and_then(Value::as_str).unwrap_or(""),
                "parameters": function.get("parameters").cloned().unwrap_or_else(|| {
                    json!({"type": "object", "properties": {}})
                }),
            }))
        })
        .collect();
    if !declarations.is_empty() {
        payload["tools"] = json!([{"functionDeclarations": declarations}]);
    }
    Ok(payload)
}

fn push_gemini_content(contents: &mut Vec<Value>, role: &str, parts: Vec<Value>) {
    if let Some(last) = contents.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(existing) = last.get_mut("parts").and_then(Value::as_array_mut)
    {
        existing.extend(parts);
        return;
    }
    contents.push(json!({"role": role, "parts": parts}));
}

pub fn build_llm_request(
    cfg: &LlmConfig,
    key: Option<&str>,
    messages: Vec<Value>,
    tools: Vec<Value>,
    metadata: &dyn ModelMetadata,
) -> Result<RequestSpec> {
    let provider = normalized_provider(&cfg.provider);
    let mut effective = cfg.clone();
    let (url, style, auth) = if is_custom(provider) {
        let endpoint = cfg.endpoint.trim();
        if endpoint.is_empty() {
            bail!("LLM endpoint is not configured; set llm.endpoint for the custom provider");
        }
        (
            endpoint.to_string(),
            WireStyle::OpenAiChat,
            AuthStyle::Bearer,
        )
    } else {
        let (model_id, resolved) =
            resolve_builtin_endpoint(Category::Llm, provider, &cfg.model, metadata)?;
        effective.model = model_id;
        let url = resolve_url(&resolved, &effective.model)?;
        let auth = auth_for(resolved.style, &resolved.sdk);
        (url, resolved.style, auth)
    };
    let headers = provider_headers(style, auth, key, true);
    let body = match style {
        WireStyle::OpenAiChat => {
            let mut payload = json!({
                "model": effective.model,
                "messages": messages,
                "max_tokens": effective.max_tokens,
                "temperature": effective.temperature,
            });
            if !tools.is_empty() {
                payload["tools"] = Value::Array(tools);
            }
            payload
        }
        WireStyle::AnthropicChat => anthropic_chat_payload(&effective, &messages, &tools)?,
        WireStyle::GeminiChat => gemini_chat_payload(&effective, &messages, &tools)?,
        other => bail!(
            "provider '{}' resolved to an unsupported chat wire format ({other:?})",
            cfg.provider
        ),
    };
    Ok(RequestSpec {
        url,
        headers,
        body: Some(body),
        wire: style,
    })
}

pub fn parse_llm_response(wire: WireStyle, value: Value) -> Result<Value> {
    match wire {
        WireStyle::AnthropicChat => normalize_anthropic_message(&value),
        WireStyle::GeminiChat => normalize_gemini_message(&value),
        WireStyle::OpenAiChat => Ok(value),
        other => bail!("wire format {other:?} does not carry chat completions"),
    }
}

fn normalize_anthropic_message(value: &Value) -> Result<Value> {
    let blocks = value
        .get("content")
        .and_then(Value::as_array)
        .context("LLM response had no content")?;
    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    text_parts.push(text.to_string());
                }
            }
            Some("tool_use") => {
                let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{}", tool_calls.len()));
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                tool_calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": input.to_string()},
                }));
            }
            _ => {}
        }
    }
    let mut message = json!({"role": "assistant", "content": text_parts.join("\n")});
    if !tool_calls.is_empty() {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    Ok(json!({"choices": [{"message": message}]}))
}

fn normalize_gemini_message(value: &Value) -> Result<Value> {
    let parts = value
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .context("LLM response had no candidates")?;
    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();
    for part in parts {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            text_parts.push(text.to_string());
        }
        if let Some(call) = part.get("functionCall") {
            let name = call.get("name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
            let id = format!("call_{}", tool_calls.len());
            tool_calls.push(json!({
                "id": id,
                "type": "function",
                "function": {"name": name, "arguments": args.to_string()},
            }));
        }
    }
    let mut message = json!({"role": "assistant", "content": text_parts.join("\n")});
    if !tool_calls.is_empty() {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    Ok(json!({"choices": [{"message": message}]}))
}

pub fn build_embeddings_request(
    cfg: &EmbeddingsConfig,
    key: Option<&str>,
    texts: &[String],
    metadata: &dyn ModelMetadata,
) -> Result<RequestSpec> {
    let provider = normalized_provider(&cfg.provider);
    let mut effective = cfg.clone();
    let (url, style, auth) = if is_custom(provider) {
        let endpoint = cfg.endpoint.trim();
        if endpoint.is_empty() {
            bail!(
                "embedding endpoint is not configured; set embeddings.endpoint for the custom provider"
            );
        }
        (
            endpoint.to_string(),
            WireStyle::OpenAiEmbeddings,
            AuthStyle::Bearer,
        )
    } else {
        let (model_id, resolved) =
            resolve_builtin_endpoint(Category::Embeddings, provider, &cfg.model, metadata)?;
        effective.model = model_id;
        let url = resolve_url(&resolved, &effective.model)?;
        let auth = auth_for(resolved.style, &resolved.sdk);
        (url, resolved.style, auth)
    };
    if style != WireStyle::OpenAiEmbeddings {
        bail!(
            "provider '{}' resolved to an unsupported embeddings wire format",
            cfg.provider
        );
    }
    let mut payload = json!({"model": effective.model, "input": texts});
    if effective.dimensions > 0 {
        payload["dimensions"] = json!(effective.dimensions);
    }
    let headers = provider_headers(style, auth, key, true);
    Ok(RequestSpec {
        url,
        headers,
        body: Some(payload),
        wire: style,
    })
}

pub fn parse_embeddings_response(value: &Value) -> Result<Vec<Vec<f32>>> {
    if let Some(data) = value.get("data").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(data.len());
        for item in data {
            let vector = item
                .get("embedding")
                .and_then(Value::as_array)
                .context("missing embedding in response")?;
            out.push(
                vector
                    .iter()
                    .filter_map(Value::as_f64)
                    .map(|x| x as f32)
                    .collect(),
            );
        }
        return Ok(out);
    }
    if let Some(vector) = value.get("embedding").and_then(Value::as_array) {
        return Ok(vec![
            vector
                .iter()
                .filter_map(Value::as_f64)
                .map(|x| x as f32)
                .collect(),
        ]);
    }
    if let Some(arrays) = value
        .pointer("/embeddings/float")
        .and_then(Value::as_array)
        .or_else(|| value.get("embeddings").and_then(Value::as_array))
    {
        let mut out = Vec::with_capacity(arrays.len());
        for entry in arrays {
            let values = entry
                .as_array()
                .or_else(|| entry.get("values").and_then(Value::as_array))
                .context("missing embedding in response")?;
            out.push(
                values
                    .iter()
                    .filter_map(Value::as_f64)
                    .map(|x| x as f32)
                    .collect(),
            );
        }
        return Ok(out);
    }
    bail!("unrecognized embeddings response shape")
}

pub fn build_ocr_request(
    cfg: &OcrConfig,
    key: Option<&str>,
    png_crop: &[u8],
    language: &str,
    metadata: &dyn ModelMetadata,
) -> Result<RequestSpec> {
    let provider = normalized_provider(&cfg.provider);
    let mut effective = cfg.clone();
    let (url, style, auth) = if is_custom(provider) {
        let endpoint = cfg.endpoint.trim();
        if endpoint.is_empty() {
            bail!("OCR endpoint is not configured; set ocr.endpoint for the custom provider");
        }
        if effective.model.trim().is_empty() {
            effective.model = "default".to_string();
        }
        (
            endpoint.to_string(),
            WireStyle::CustomOcr,
            AuthStyle::Bearer,
        )
    } else {
        let (model_id, resolved) =
            resolve_builtin_endpoint(Category::Ocr, provider, &cfg.model, metadata)?;
        effective.model = model_id;
        let url = resolve_url(&resolved, &effective.model)?;
        let auth = auth_for(resolved.style, &resolved.sdk);
        (url, resolved.style, auth)
    };
    let model = effective.model.trim().to_string();
    let headers = provider_headers(style, auth, key, true);
    let base64 = base64_encode(png_crop);
    let data_uri = format!("data:image/png;base64,{base64}");
    let language_hint = if language.trim().is_empty() {
        String::new()
    } else {
        format!("\nLanguage hint: {}", language.trim())
    };
    let prompt = format!(
        "Extract all visible text from this screenshot image. Return only the text, preserving reading order.{language_hint}"
    );
    let body = match style {
        WireStyle::CustomOcr => {
            json!({"image_base64": base64, "model": model, "language": language})
        }
        WireStyle::MistralOcr => json!({
            "model": model,
            "document": {"type": "image_url", "image_url": data_uri},
        }),
        WireStyle::OpenAiChat => json!({
            "model": model,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": prompt},
                    {"type": "image_url", "image_url": {"url": data_uri}},
                ],
            }],
            "max_tokens": 2048,
        }),
        WireStyle::AnthropicChat => json!({
            "model": model,
            "max_tokens": 2048,
            "messages": [{
                "role": "user",
                "content": [
                    {
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": "image/png",
                            "data": base64,
                        },
                    },
                    {"type": "text", "text": prompt},
                ],
            }],
        }),
        WireStyle::GeminiChat => json!({
            "contents": [{
                "role": "user",
                "parts": [
                    {"inline_data": {"mime_type": "image/png", "data": base64}},
                    {"text": prompt},
                ],
            }],
        }),
        other => bail!(
            "provider '{}' resolved to an unsupported OCR wire format ({other:?})",
            cfg.provider
        ),
    };
    Ok(RequestSpec {
        url,
        headers,
        body: Some(body),
        wire: style,
    })
}

pub fn parse_ocr_response(
    wire: WireStyle,
    value: &Value,
    language: &str,
) -> Result<(String, f32, String)> {
    match wire {
        WireStyle::MistralOcr => {
            let text = value
                .get("pages")
                .and_then(Value::as_array)
                .map(|pages| {
                    pages
                        .iter()
                        .filter_map(|page| page.get("markdown").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n\n")
                })
                .unwrap_or_default();
            Ok((text, 0.0, language.to_string()))
        }
        WireStyle::OpenAiChat => {
            let text = value
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Ok((text, 0.0, language.to_string()))
        }
        WireStyle::AnthropicChat => {
            let text = value
                .get("content")
                .and_then(Value::as_array)
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|block| block.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            Ok((text, 0.0, language.to_string()))
        }
        WireStyle::GeminiChat => {
            let text = value
                .pointer("/candidates/0/content/parts")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            Ok((text, 0.0, language.to_string()))
        }
        WireStyle::CustomOcr => Ok(parse_custom_ocr_response(value, language)),
        other => bail!("wire format {other:?} does not carry OCR results"),
    }
}

fn parse_custom_ocr_response(value: &Value, language: &str) -> (String, f32, String) {
    let confidence = value
        .get("confidence")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let response_language = value
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or(language)
        .to_string();
    if let Some(texts) = value.get("texts").and_then(Value::as_array) {
        let text = texts
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        return (text, confidence, response_language);
    }
    let text = value
        .get("text")
        .or_else(|| value.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    (text, confidence, response_language)
}

pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::metadata::{FileModelMetadata, provider_cache_path};
    use crate::daemon::models_dev::embedded_provider;

    fn header<'a>(spec: &'a RequestSpec, name: &str) -> Option<&'a str> {
        spec.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-providers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_shard(dir: &std::path::Path, provider: &str, shard: &str) {
        let path = provider_cache_path(dir, provider);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, shard).unwrap();
        FileModelMetadata::new(dir.to_path_buf()).evict_provider_cache(provider);
    }

    fn sample_shard(provider: &str) -> String {
        let dir = temp_dir(&format!("shard-{provider}"));
        let seed = embedded_provider(provider).expect("bundled provider");
        let json = serde_json::to_string(&json!({
            "id": seed.id,
            "name": seed.name,
            "doc": seed.doc,
            "env": seed.env,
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
        let _ = std::fs::remove_dir_all(&dir);
        json
    }

    #[test]
    fn provider_lists_come_from_models_dev_index() {
        let data_dir = temp_dir("index");
        let metadata = FileModelMetadata::new(data_dir.clone());
        let index = metadata.load_index();
        let llm = provider_options(&index, Category::Llm);
        assert!(
            llm.iter()
                .any(|(id, label)| id == "openai" && label == "OpenAI")
        );
        assert!(llm.iter().any(|(id, _)| id == "openrouter"));
        let embeddings = provider_options(&index, Category::Embeddings);
        assert!(embeddings.iter().any(|(id, _)| id == "cohere"));
        assert!(embeddings.iter().any(|(id, _)| id == "openai"));
        assert!(!embeddings.iter().any(|(id, _)| id == "anthropic"));
        assert_eq!(
            default_api_key_env(Category::Llm, "openai", &metadata),
            "OPENAI_API_KEY"
        );
        assert_eq!(
            default_api_key_env(Category::Llm, "google", &metadata),
            "GEMINI_API_KEY"
        );
        assert_eq!(
            default_api_key_env(Category::Llm, "http", &metadata),
            "HYPRRECAL_LLM_API_KEY"
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn model_catalog_and_defaults_use_models_dev_metadata() {
        let data_dir = temp_dir("models");
        let metadata = FileModelMetadata::new(data_dir.clone());
        let llm = provider_models(Category::Llm, "openai", &metadata).unwrap();
        assert!(llm.iter().any(|model| model.id == "gpt-4o-mini"));
        assert!(llm.iter().all(|model| model.id != "text-embedding-3-small"));
        let embeddings = provider_models(Category::Embeddings, "openai", &metadata).unwrap();
        let small = embeddings
            .iter()
            .find(|model| model.id == "text-embedding-3-small")
            .expect("embedding model");
        assert_eq!(small.output, Some(1536));
        assert_eq!(
            default_model(Category::Embeddings, "openai", &metadata).as_deref(),
            Some("text-embedding-3-small")
        );
        let ocr = provider_models(Category::Ocr, "mistral", &metadata).unwrap();
        assert!(ocr.iter().any(|model| model.id.contains("mistral-ocr")));
        assert_eq!(
            default_model(Category::Ocr, "mistral", &metadata).as_deref(),
            Some("mistral-ocr-4-1")
        );
        assert_eq!(
            default_model(Category::Llm, "openrouter", &metadata).as_deref(),
            Some("openrouter/auto")
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn openai_chat_request_uses_models_dev_base_url_and_bearer() {
        let data_dir = temp_dir("openai");
        let metadata = FileModelMetadata::new(data_dir.clone());
        let cfg = LlmConfig {
            provider: "openai".into(),
            model: "gpt-4o-mini".into(),
            ..LlmConfig::default()
        };
        let spec = build_llm_request(
            &cfg,
            Some("sk-test"),
            vec![json!({"role": "user", "content": "hi"})],
            vec![],
            &metadata,
        )
        .unwrap();
        assert_eq!(spec.url, "https://api.openai.com/v1/chat/completions");
        assert_eq!(header(&spec, "Authorization"), Some("Bearer sk-test"));
        assert_eq!(header(&spec, "Content-Type"), Some("application/json"));
        assert_eq!(spec.wire, WireStyle::OpenAiChat);
        assert_eq!(spec.body.as_ref().unwrap()["model"], "gpt-4o-mini");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn anthropic_chat_request_maps_tools_and_normalizes_response() {
        let data_dir = temp_dir("anthropic");
        let metadata = FileModelMetadata::new(data_dir.clone());
        let cfg = LlmConfig {
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            max_tokens: 512,
            ..LlmConfig::default()
        };
        let messages = vec![
            json!({"role": "system", "content": "be brief"}),
            json!({"role": "user", "content": "hello"}),
            json!({"role": "assistant", "content": null, "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {"name": "read_note", "arguments": "{\"id\":\"n1\"}"}
            }]}),
            json!({"role": "tool", "tool_call_id": "call_1", "content": "note body"}),
        ];
        let tools = vec![json!({
            "type": "function",
            "function": {"name": "read_note", "description": "Read a note", "parameters": {"type": "object"}}
        })];
        let spec = build_llm_request(&cfg, Some("key"), messages, tools, &metadata).unwrap();
        assert_eq!(spec.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(header(&spec, "x-api-key"), Some("key"));
        assert_eq!(header(&spec, "anthropic-version"), Some("2023-06-01"));
        assert_eq!(header(&spec, "Authorization"), None);
        let body = spec.body.as_ref().unwrap();
        assert_eq!(body["system"], "be brief");
        assert_eq!(body["tools"][0]["name"], "read_note");
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
        assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");

        let normalized = parse_llm_response(
            spec.wire,
            json!({
                "content": [
                    {"type": "text", "text": "checking"},
                    {"type": "tool_use", "id": "toolu_1", "name": "read_note", "input": {"id": "n1"}}
                ]
            }),
        )
        .unwrap();
        let message = &normalized["choices"][0]["message"];
        assert_eq!(message["content"], "checking");
        assert_eq!(message["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(message["tool_calls"][0]["function"]["name"], "read_note");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn gemini_chat_request_maps_history_and_tool_calls() {
        let data_dir = temp_dir("gemini");
        let metadata = FileModelMetadata::new(data_dir.clone());
        let cfg = LlmConfig {
            provider: "google".into(),
            model: "gemini-2.5-flash".into(),
            max_tokens: 256,
            ..LlmConfig::default()
        };
        let messages = vec![
            json!({"role": "system", "content": "be brief"}),
            json!({"role": "user", "content": "hello"}),
            json!({"role": "assistant", "content": null, "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {"name": "read_note", "arguments": "{\"id\":\"n1\"}"}
            }]}),
            json!({"role": "tool", "tool_call_id": "call_1", "content": "note body"}),
        ];
        let tools = vec![json!({
            "type": "function",
            "function": {"name": "read_note", "description": "Read a note", "parameters": {"type": "object"}}
        })];
        let spec = build_llm_request(&cfg, Some("key"), messages, tools, &metadata).unwrap();
        assert_eq!(
            spec.url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
        );
        assert_eq!(header(&spec, "x-goog-api-key"), Some("key"));
        let body = spec.body.as_ref().unwrap();
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "be brief");
        assert_eq!(body["contents"][0]["parts"][0]["text"], "hello");
        assert_eq!(
            body["contents"][1]["parts"][0]["functionCall"]["name"],
            "read_note"
        );
        assert_eq!(
            body["contents"][2]["parts"][0]["functionResponse"]["name"],
            "read_note"
        );
        assert_eq!(
            body["tools"][0]["functionDeclarations"][0]["name"],
            "read_note"
        );

        let normalized = parse_llm_response(
            spec.wire,
            json!({"candidates": [{"content": {"parts": [
                {"text": "done"},
                {"functionCall": {"name": "read_note", "args": {"id": "n1"}}}
            ]}}]}),
        )
        .unwrap();
        let message = &normalized["choices"][0]["message"];
        assert_eq!(message["content"], "done");
        assert_eq!(message["tool_calls"][0]["function"]["name"], "read_note");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn custom_llm_uses_configured_url_and_openai_shape() {
        let data_dir = temp_dir("custom");
        let metadata = FileModelMetadata::new(data_dir.clone());
        let cfg = LlmConfig {
            provider: "custom".into(),
            endpoint: "http://127.0.0.1:11434/v1/chat/completions".into(),
            model: "local-model".into(),
            ..LlmConfig::default()
        };
        let spec = build_llm_request(&cfg, None, vec![], vec![], &metadata).unwrap();
        assert_eq!(spec.url, "http://127.0.0.1:11434/v1/chat/completions");
        assert_eq!(spec.wire, WireStyle::OpenAiChat);
        assert_eq!(header(&spec, "Authorization"), None);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn embeddings_requests_use_models_dev_openai_compatible_endpoints() {
        let data_dir = temp_dir("embeddings");
        let metadata = FileModelMetadata::new(data_dir.clone());
        let texts = vec!["hello".to_string()];
        let cfg = EmbeddingsConfig {
            provider: "openai".into(),
            model: "text-embedding-3-small".into(),
            dimensions: 512,
            ..EmbeddingsConfig::default()
        };
        let spec = build_embeddings_request(&cfg, Some("key"), &texts, &metadata).unwrap();
        assert_eq!(spec.url, "https://api.openai.com/v1/embeddings");
        assert_eq!(header(&spec, "Authorization"), Some("Bearer key"));
        let body = spec.body.as_ref().unwrap();
        assert_eq!(body["model"], "text-embedding-3-small");
        assert_eq!(body["input"][0], "hello");
        assert_eq!(body["dimensions"], 512);

        let cohere = EmbeddingsConfig {
            provider: "cohere".into(),
            model: "embed-v4.0".into(),
            dimensions: 1536,
            ..EmbeddingsConfig::default()
        };
        let spec = build_embeddings_request(&cohere, Some("k"), &texts, &metadata).unwrap();
        assert_eq!(
            spec.url,
            "https://api.cohere.ai/compatibility/v1/embeddings"
        );
        assert_eq!(spec.body.as_ref().unwrap()["input"][0], "hello");

        let mistral = EmbeddingsConfig {
            provider: "mistral".into(),
            model: "mistral-embed".into(),
            dimensions: 1024,
            ..EmbeddingsConfig::default()
        };
        let spec = build_embeddings_request(&mistral, Some("m"), &texts, &metadata).unwrap();
        assert_eq!(spec.url, "https://api.mistral.ai/v1/embeddings");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn parses_provider_embedding_shapes() {
        let openai = json!({"data": [{"embedding": [1.0, 2.0]}]});
        assert_eq!(parse_embeddings_response(&openai).unwrap()[0].len(), 2);
        let cohere = json!({"embeddings": {"float": [[1.0, 2.0]]}});
        assert_eq!(parse_embeddings_response(&cohere).unwrap()[0].len(), 2);
        let single = json!({"embedding": [1.0]});
        assert_eq!(parse_embeddings_response(&single).unwrap().len(), 1);
    }

    #[test]
    fn ocr_requests_use_models_dev_wire_formats_and_parse_text() {
        let data_dir = temp_dir("ocr");
        let metadata = FileModelMetadata::new(data_dir.clone());
        let png = [1_u8, 2, 3];
        let mistral = OcrConfig {
            provider: "mistral".into(),
            model: "mistral-ocr-4-1".into(),
            ..OcrConfig::default()
        };
        let spec = build_ocr_request(&mistral, Some("mk"), &png, "eng", &metadata).unwrap();
        assert_eq!(spec.url, "https://api.mistral.ai/v1/ocr");
        assert_eq!(spec.wire, WireStyle::MistralOcr);
        assert_eq!(spec.body.as_ref().unwrap()["model"], "mistral-ocr-4-1");
        assert_eq!(
            parse_ocr_response(spec.wire, &json!({"pages": [{"markdown": "hello"}]}), "eng")
                .unwrap()
                .0,
            "hello"
        );

        let openai = OcrConfig {
            provider: "openai".into(),
            model: "gpt-4o-mini".into(),
            ..OcrConfig::default()
        };
        let spec = build_ocr_request(&openai, Some("ok"), &png, "eng", &metadata).unwrap();
        assert_eq!(spec.url, "https://api.openai.com/v1/chat/completions");
        assert_eq!(spec.wire, WireStyle::OpenAiChat);
        assert_eq!(
            parse_ocr_response(
                spec.wire,
                &json!({"choices": [{"message": {"content": "screen text"}}]}),
                "eng"
            )
            .unwrap()
            .0,
            "screen text"
        );

        let anthropic = OcrConfig {
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            ..OcrConfig::default()
        };
        let spec = build_ocr_request(&anthropic, Some("ak"), &png, "eng", &metadata).unwrap();
        assert_eq!(spec.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(spec.wire, WireStyle::AnthropicChat);
        assert_eq!(header(&spec, "x-api-key"), Some("ak"));

        let google = OcrConfig {
            provider: "google".into(),
            model: "gemini-2.5-flash".into(),
            ..OcrConfig::default()
        };
        let spec = build_ocr_request(&google, Some("gk"), &png, "eng", &metadata).unwrap();
        assert!(
            spec.url
                .ends_with("/v1beta/models/gemini-2.5-flash:generateContent")
        );
        assert_eq!(spec.wire, WireStyle::GeminiChat);

        let custom = OcrConfig {
            provider: "http".into(),
            endpoint: "http://127.0.0.1:9000/ocr".into(),
            model: "custom-ocr".into(),
            ..OcrConfig::default()
        };
        let spec = build_ocr_request(&custom, None, &png, "eng", &metadata).unwrap();
        assert_eq!(spec.url, "http://127.0.0.1:9000/ocr");
        assert_eq!(spec.wire, WireStyle::CustomOcr);
        assert_eq!(
            parse_ocr_response(
                spec.wire,
                &json!({"text": "custom", "confidence": 0.9}),
                "eng"
            )
            .unwrap()
            .0,
            "custom"
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn cached_provider_shard_extends_supported_providers_and_models() {
        let data_dir = temp_dir("cached-shard");
        let metadata = FileModelMetadata::new(data_dir.clone());
        write_shard(
            &data_dir,
            "acme",
            &sample_shard("openai").replace("\"openai\"", "\"acme\""),
        );
        let models = provider_models(Category::Llm, "acme", &metadata).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "sample");
        assert!(models[0].vision);
        assert!(models[0].tools);
        let cfg = LlmConfig {
            provider: "acme".into(),
            model: "sample".into(),
            ..LlmConfig::default()
        };
        let spec = build_llm_request(&cfg, Some("k"), vec![], vec![], &metadata).unwrap();
        assert_eq!(spec.url, "https://example.test/v1/chat/completions");
        assert_eq!(header(&spec, "Authorization"), Some("Bearer k"));
        let ocr_cfg = OcrConfig {
            provider: "acme".into(),
            model: "sample".into(),
            ..OcrConfig::default()
        };
        let ocr = build_ocr_request(&ocr_cfg, Some("k"), &[1, 2], "eng", &metadata).unwrap();
        assert_eq!(ocr.url, "https://example.test/v1/chat/completions");
        // A manual model id not listed by models.dev still uses the provider's
        // compatible wire contract.
        let manual = LlmConfig {
            provider: "acme".into(),
            model: "newer-model".into(),
            ..LlmConfig::default()
        };
        let spec = build_llm_request(&manual, Some("k"), vec![], vec![], &metadata).unwrap();
        assert_eq!(spec.body.as_ref().unwrap()["model"], "newer-model");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn uncached_custom_provider_names_and_unconfigured_endpoints_fail_clearly() {
        let data_dir = temp_dir("unknown");
        let metadata = FileModelMetadata::new(data_dir.clone());
        let missing = LlmConfig {
            provider: "not-a-provider".into(),
            model: "model".into(),
            ..LlmConfig::default()
        };
        let err = build_llm_request(&missing, None, vec![], vec![], &metadata)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no models.dev metadata"), "{err}");
        let custom = EmbeddingsConfig {
            provider: "http".into(),
            endpoint: String::new(),
            model: "m".into(),
            ..EmbeddingsConfig::default()
        };
        let err = build_embeddings_request(&custom, None, &[], &metadata)
            .unwrap_err()
            .to_string();
        assert!(err.contains("endpoint is not configured"), "{err}");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn base_url_templates_require_named_environment_variables() {
        let err = expand_base_url("https://${HYPRRECAL_TEST_MISSING_ENV}.example/v1")
            .unwrap_err()
            .to_string();
        assert!(err.contains("HYPRRECAL_TEST_MISSING_ENV"), "{err}");
        let err = expand_base_url("https://${bad-name}.example/v1")
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid environment variable"), "{err}");
    }

    #[test]
    fn provider_config_validation_uses_models_dev_metadata() {
        let data_dir = temp_dir("validation");
        let metadata = FileModelMetadata::new(data_dir.clone());
        assert!(is_valid_provider(Category::Llm, "openai", &metadata));
        assert!(is_valid_provider(Category::Llm, "openrouter", &metadata));
        assert!(is_valid_provider(Category::Embeddings, "cohere", &metadata));
        assert!(is_valid_provider(Category::Ocr, "local", &metadata));
        assert!(!is_valid_provider(Category::Llm, "local", &metadata));
        assert!(!is_valid_provider(
            Category::Llm,
            "not-a-real-provider",
            &metadata
        ));
        assert!(!is_valid_provider(
            Category::Embeddings,
            "anthropic",
            &metadata
        ));
        assert!(is_valid_provider(Category::Llm, "http", &metadata));
        assert!(!llm_configured(&LlmConfig::default(), &metadata));
        assert!(llm_configured(
            &LlmConfig {
                provider: "openai".into(),
                ..LlmConfig::default()
            },
            &metadata
        ));
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn base64_known_values() {
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
    }
}
