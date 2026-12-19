//! Bounded web search for the chat copilot.
//!
//! The tool is disabled until `web_search.enabled` is set. It sends only the
//! sanitized query text (never capture content or notes) to one configured
//! provider endpoint. Responses are capped, timeouts are enforced, redirects
//! are disabled, and API keys are read from the named environment variable at
//! call time. Failures return short messages so keys and bodies never leak.

use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{io::Read, time::Duration};

use crate::daemon::config::{Config, WebSearchConfig};
use crate::daemon::ports::SecretSource;

/// Hard cap on one provider response body.
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Hard cap on the query text sent to a provider.
const MAX_QUERY_CHARS: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Trim and bound the query before it leaves the machine.
pub fn sanitize_query(raw: &str) -> Result<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let query: String = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_QUERY_CHARS)
        .collect();
    if query.is_empty() {
        bail!("web search query is empty");
    }
    Ok(query)
}

fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_results(value: &Value, limit: usize) -> Vec<SearchResult> {
    if limit == 0 {
        return Vec::new();
    }
    let items = value
        .get("results")
        .and_then(Value::as_array)
        .or_else(|| {
            value
                .get("web")
                .and_then(|web| web.get("results"))
                .and_then(Value::as_array)
        })
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in items {
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .map(strip_tags)
            .unwrap_or_default();
        let url = item
            .get("url")
            .or_else(|| item.get("link"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() || !(url.starts_with("https://") || url.starts_with("http://")) {
            continue;
        }
        let snippet = item
            .get("description")
            .or_else(|| item.get("content"))
            .or_else(|| item.get("snippet"))
            .and_then(Value::as_str)
            .map(strip_tags)
            .unwrap_or_default();
        out.push(SearchResult {
            title: title.chars().take(200).collect(),
            url: url.chars().take(500).collect(),
            snippet: snippet.chars().take(400).collect(),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn api_key(
    secrets: &dyn SecretSource,
    cfg: &WebSearchConfig,
    required: bool,
) -> Result<Option<String>> {
    let name = cfg.api_key_env.trim();
    if name.is_empty() {
        if required {
            bail!("web_search.api_key_env is not set");
        }
        return Ok(None);
    }
    match secrets.get(name) {
        Some(key) if !key.is_empty() => Ok(Some(key)),
        Some(_) => {
            if required {
                bail!("web search API key environment variable {name} is empty");
            }
            Ok(None)
        }
        None => {
            if required {
                bail!("web search API key environment variable {name} is not set");
            }
            Ok(None)
        }
    }
}

/// Run one bounded web search with the configured provider. API keys come
/// through the `SecretSource` port, never directly from the environment.
pub fn search(
    secrets: &dyn SecretSource,
    cfg: &Config,
    query: &str,
    limit: Option<usize>,
) -> Result<Vec<SearchResult>> {
    if !cfg.web_search.enabled {
        bail!("web search is disabled (set web_search.enabled)");
    }
    let query = sanitize_query(query)?;
    let max = cfg.web_search.max_results.clamp(1, 10);
    let limit = limit.unwrap_or(max).clamp(1, max);
    let endpoint = cfg.web_search.resolved_endpoint();
    if endpoint.is_empty() {
        bail!("web search endpoint is not configured");
    }
    let client = Client::builder()
        .timeout(Duration::from_millis(cfg.web_search.timeout_ms.max(500)))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("building web search client")?;
    let response = match cfg.web_search.provider.as_str() {
        "brave" => {
            let key =
                api_key(secrets, &cfg.web_search, true)?.context("missing web search API key")?;
            client
                .get(endpoint)
                .query(&[("q", query.as_str()), ("count", &limit.to_string())])
                .header("Accept", "application/json")
                .header("X-Subscription-Token", key)
                .send()
                .context("sending web search request")?
        }
        "tavily" => {
            let key =
                api_key(secrets, &cfg.web_search, true)?.context("missing web search API key")?;
            client
                .post(endpoint)
                .bearer_auth(key)
                .json(&json!({
                    "query": query,
                    "max_results": limit,
                    "search_depth": "basic",
                }))
                .send()
                .context("sending web search request")?
        }
        "custom" => {
            let mut request = client.post(endpoint).json(&json!({
                "query": query,
                "limit": limit,
            }));
            if let Some(key) = api_key(secrets, &cfg.web_search, false)? {
                request = request.bearer_auth(key);
            }
            request.send().context("sending web search request")?
        }
        other => bail!("unsupported web_search.provider '{other}'"),
    };
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        bail!("web search response is too large");
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("reading web search response")?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        bail!("web search response is too large");
    }
    if !status.is_success() {
        bail!("web search provider returned HTTP {status}");
    }
    let value: Value =
        serde_json::from_slice(&bytes).context("web search provider returned invalid JSON")?;
    Ok(parse_results(&value, limit))
}

/// Tool-friendly JSON rendering of search results.
pub fn results_json(results: &[SearchResult]) -> Value {
    json!({ "results": results })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::config::Config;

    #[test]
    fn parses_brave_and_generic_result_shapes() {
        let brave = json!({
            "web": { "results": [
                { "title": "Hyprland <strong>Wiki</strong>", "url": "https://wiki.hypr.land/", "description": "Window rules" },
                { "title": "", "url": "https://empty.example/", "description": "skip" },
                { "title": "Bad", "url": "javascript:alert(1)", "description": "skip" }
            ]}
        });
        let results = parse_results(&brave, 5);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "Hyprland Wiki");
        assert_eq!(results[0].url, "https://wiki.hypr.land/");

        let generic = json!({
            "results": [
                { "title": "Rust", "link": "https://rust-lang.org/", "snippet": "Language" }
            ]
        });
        let results = parse_results(&generic, 5);
        assert_eq!(results[0].snippet, "Language");
        assert!(parse_results(&generic, 0).is_empty());
    }

    #[test]
    fn queries_are_sanitized_and_bounded() {
        assert!(sanitize_query("  \n\t ").is_err());
        let long = format!("  hello\nworld {}", "x".repeat(1_000));
        let query = sanitize_query(&long).unwrap();
        assert_eq!(query.chars().count(), MAX_QUERY_CHARS);
        assert!(!query.contains('\n'));
        assert!(query.starts_with("hello world "));
    }

    #[test]
    fn endpoints_resolve_by_provider_and_validation_fails_closed() {
        let mut cfg = Config::default();
        assert!(!cfg.web_search.enabled);
        let secrets = crate::adapters::runtime::MapSecrets::default();
        assert!(search(&secrets, &cfg, "hyprland", None).is_err());

        cfg.web_search.enabled = true;
        assert_eq!(
            cfg.web_search.resolved_endpoint(),
            "https://api.search.brave.com/res/v1/web/search"
        );
        cfg.validate().unwrap();

        cfg.web_search.provider = "tavily".into();
        assert_eq!(
            cfg.web_search.resolved_endpoint(),
            "https://api.tavily.com/search"
        );
        cfg.validate().unwrap();

        cfg.web_search.provider = "custom".into();
        cfg.web_search.endpoint.clear();
        assert!(cfg.validate().is_err());
        cfg.web_search.endpoint = "http://example.com/search".into();
        assert!(cfg.validate().is_err());
        cfg.web_search.endpoint = "http://127.0.0.1:8080/search".into();
        cfg.validate().unwrap();

        cfg.web_search.provider = "other".into();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn missing_api_key_is_reported_without_a_key_value() {
        let cfg = WebSearchConfig {
            api_key_env: "HYPRRECAL_TEST_MISSING_KEY_XYZ".into(),
            ..Default::default()
        };
        let secrets = crate::adapters::runtime::MapSecrets::default();
        let error = api_key(&secrets, &cfg, true).unwrap_err().to_string();
        assert!(error.contains("not set"));
        assert!(!error.contains("HYPRRECAL_TEST_MISSING_KEY_XYZ="));
        assert!(api_key(&secrets, &cfg, false).unwrap().is_none());
    }
}
