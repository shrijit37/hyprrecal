//! Blocking provider transport for GUI chat, note tools, and the stdio MCP
//! server.
//!
//! Requests are built and parsed by [`crate::daemon::providers`]; this adapter
//! only performs the bounded HTTP call without redirects and with credential
//! headers marked sensitive. MCP vector search and GUI chat share it so there
//! is one embedding/vector path.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::io::Read;
use std::time::Duration;

use crate::adapters::vector;
use crate::daemon::config::Config;
use crate::daemon::copilot::{self, ChatMessage, ChatReply, ToolSpec};
use crate::daemon::ports::{ModelMetadata, SecretSource};
use crate::daemon::providers::{self, RequestSpec};

/// Hard cap for chat/embedding/vector endpoint responses so a compromised
/// endpoint cannot exhaust GUI memory.
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Send one prepared provider request. Redirects are refused, the response is
/// bounded, and non-success responses report only the status.
pub fn post_provider_spec(spec: &RequestSpec, timeout_ms: u64) -> Result<Value> {
    if spec.url.trim().is_empty() {
        bail!("endpoint is not configured");
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(timeout_ms.max(1_000)))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("building HTTP client")?;
    let body = serde_json::to_vec(spec.body.as_ref().unwrap_or(&Value::Null))?;
    // Credential headers are marked sensitive so they cannot leak in debug
    // output, matching the daemon request path.
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in &spec.headers {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())?;
        let mut value = reqwest::header::HeaderValue::from_str(value)?;
        if !matches!(
            name.as_str(),
            "content-type" | "anthropic-version" | "accept"
        ) {
            value.set_sensitive(true);
        }
        headers.insert(name, value);
    }
    let request = client.post(&spec.url).headers(headers).body(body);
    let mut response = request.send().context("sending the request")?;
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        bail!("endpoint response exceeds {MAX_RESPONSE_BYTES} bytes");
    }
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("reading the response")?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        bail!("endpoint response exceeds {MAX_RESPONSE_BYTES} bytes");
    }
    let body = String::from_utf8_lossy(&bytes);
    if !status.is_success() {
        // Only the status: an untrusted endpoint controls the body text.
        bail!("endpoint returned {status}");
    }
    serde_json::from_str(&body).context("endpoint returned invalid JSON")
}

/// Build and send one chat completion request, then parse the normalized
/// OpenAI-shaped message into content plus bounded tool calls.
pub fn complete_chat(
    cfg: &Config,
    metadata: &dyn ModelMetadata,
    secrets: &dyn SecretSource,
    history: &[ChatMessage],
    context: &str,
    tools: &[ToolSpec],
) -> Result<ChatReply> {
    let messages = copilot::build_chat_messages(history, context, cfg.chat.max_context_chars);
    let tool_values: Vec<Value> = tools.iter().map(ToolSpec::to_json).collect();
    let key = secrets
        .get(&cfg.llm.api_key_env)
        .filter(|key| !key.is_empty());
    let spec =
        providers::build_llm_request(&cfg.llm, key.as_deref(), messages, tool_values, metadata)?;
    let wire = spec.wire;
    let value =
        post_provider_spec(&spec, cfg.llm.timeout_ms).context("calling the LLM provider")?;
    let value = providers::parse_llm_response(wire, value)?;
    copilot::parse_chat_reply(&value)
}

/// Embed one query through the shared provider registry. `send` performs the
/// HTTP request, so tests can observe the built request without a network.
pub fn embed_query_with(
    cfg: &Config,
    metadata: &dyn ModelMetadata,
    secrets: &dyn SecretSource,
    query: &str,
    send: impl FnOnce(&RequestSpec, u64) -> Result<Value>,
) -> Result<Vec<f32>> {
    let key = secrets
        .get(&cfg.embeddings.api_key_env)
        .filter(|key| !key.is_empty());
    let spec = providers::build_embeddings_request(
        &cfg.embeddings,
        key.as_deref(),
        &[query.to_string()],
        metadata,
    )?;
    let response = send(&spec, cfg.embeddings.timeout_ms).context("embedding the query")?;
    providers::parse_embeddings_response(&response)?
        .into_iter()
        .next()
        .context("embedding response had no vector")
}

fn embed_query(
    cfg: &Config,
    metadata: &dyn ModelMetadata,
    secrets: &dyn SecretSource,
    query: &str,
) -> Result<Vec<f32>> {
    embed_query_with(cfg, metadata, secrets, query, post_provider_spec)
}

/// Query the configured vector store with an embedding of `query`. Local
/// stores read `<data_dir>/vectors`; HTTP stores post the vector with the
/// configured key environment variable.
pub fn vector_query(
    cfg: &Config,
    metadata: &dyn ModelMetadata,
    secrets: &dyn SecretSource,
    data_dir: &std::path::Path,
    query: &str,
    top_k: usize,
) -> Result<Value> {
    if !(cfg.embeddings.enabled && cfg.vector_store.enabled) {
        bail!("vector search is not configured");
    }
    let top_k = top_k.clamp(1, 32);
    let query_vector = embed_query(cfg, metadata, secrets, query)?;
    if cfg.vector_store.adapter == "local" {
        let matches = vector::query_local(
            &vector::path_in(data_dir, &cfg.vector_store.collection),
            &query_vector,
            top_k,
        )?;
        return Ok(vector::matches_json(&matches));
    }
    let secret = secrets
        .get(&cfg.vector_store.api_key_env)
        .filter(|key| !key.is_empty());
    post_json(
        &cfg.vector_store.endpoint,
        secret.as_deref(),
        &json!({
            "collection": cfg.vector_store.collection,
            "query": query_vector,
            "top_k": top_k,
        }),
        cfg.vector_store.timeout_ms,
    )
    .context("querying the vector store")
}

/// POST a bearer-authenticated JSON payload with a bounded, redirect-free
/// response. Used for remote vector-store queries.
pub fn post_json(
    endpoint: &str,
    secret: Option<&str>,
    payload: &Value,
    timeout_ms: u64,
) -> Result<Value> {
    if endpoint.trim().is_empty() {
        bail!("endpoint is not configured");
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(timeout_ms.max(1_000)))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("building HTTP client")?;
    let mut request = client.post(endpoint).json(payload);
    if let Some(secret) = secret {
        request = request.bearer_auth(secret);
    }
    let mut response = request.send().context("sending the request")?;
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        bail!("endpoint response exceeds {MAX_RESPONSE_BYTES} bytes");
    }
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("reading the response")?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        bail!("endpoint response exceeds {MAX_RESPONSE_BYTES} bytes");
    }
    let body = String::from_utf8_lossy(&bytes);
    if !status.is_success() {
        // Only the status: an untrusted endpoint controls the body text.
        bail!("endpoint returned {status}");
    }
    serde_json::from_str(&body).context("endpoint returned invalid JSON")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::metadata::FileModelMetadata;
    use crate::adapters::runtime::MapSecrets;

    #[test]
    fn builtin_embedding_providers_resolve_without_an_endpoint() {
        let data_dir = std::env::temp_dir().join(format!(
            "hyprrecal-provider-http-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let shard_dir = data_dir.join("models_dev").join("providers");
        std::fs::create_dir_all(&shard_dir).unwrap();
        std::fs::write(
            shard_dir.join("openai.json"),
            json!({
                "id": "openai",
                "name": "OpenAI",
                "models": {
                    "text-embedding-3-small": {
                        "id": "text-embedding-3-small",
                        "type": "embedding",
                        "api": {
                            "embeddings": {
                                "base_url": "https://embeddings.test/v1",
                                "sdk": { "aisdk": "@ai-sdk/openai" }
                            }
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let cfg = Config {
            embeddings: crate::daemon::config::EmbeddingsConfig {
                enabled: true,
                provider: "openai".into(),
                model: "text-embedding-3-small".into(),
                ..Default::default()
            },
            ..Config::default()
        };
        let metadata = FileModelMetadata::new(data_dir.clone());
        let secrets = MapSecrets::default();
        let mut seen = None;
        let vector = embed_query_with(&cfg, &metadata, &secrets, "hello", |spec, _| {
            seen = Some(spec.url.clone());
            Ok(json!({ "data": [{ "embedding": [1.0, 2.0] }] }))
        })
        .unwrap();
        assert_eq!(vector, vec![1.0, 2.0]);
        assert_eq!(seen.unwrap(), "https://embeddings.test/v1/embeddings");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn post_json_rejects_oversized_responses() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_RESPONSE_BYTES + 1
            );
        });
        let error = post_json(
            &format!("http://{addr}/v1/chat"),
            None,
            &json!({ "probe": true }),
            5_000,
        )
        .unwrap_err()
        .to_string();
        server.join().unwrap();
        assert!(error.contains("exceeds"), "{error}");
    }
}
