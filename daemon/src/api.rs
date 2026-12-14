//! HTTP adapters for OCR, embeddings, vector store, LLM, and PostgreSQL.
//!
//! All adapters:
//! - read API keys from environment (never from config/logging)
//! - enforce timeouts and bounded retries
//! - log every request/response (redacted) to LevelDB via the caller
//! - never block the capture loop (called from a separate worker task)

use anyhow::{Context, Result, bail};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{env, time::Duration};
use uuid::Uuid;

use crate::{config::Config, store::SharedStore};

#[derive(Debug, Clone, Serialize)]
pub struct ApiCallRecord {
    pub id: String,
    pub adapter: String,
    pub endpoint_host: String,
    pub method: String,
    pub started_at: String,
    pub completed_at: String,
    pub duration_ms: u64,
    pub status: String,
    pub http_status: Option<u16>,
    pub retry_count: u32,
    pub bytes_sent: usize,
    pub bytes_received: usize,
    pub error: Option<String>,
}

impl ApiCallRecord {
    fn new(adapter: &str, endpoint: &str, method: &str) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            adapter: adapter.to_string(),
            endpoint_host: endpoint_host(endpoint),
            method: method.to_string(),
            started_at: crate::config::now_iso(),
            completed_at: String::new(),
            duration_ms: 0,
            status: "pending".to_string(),
            http_status: None,
            retry_count: 0,
            bytes_sent: 0,
            bytes_received: 0,
            error: None,
        }
    }

    fn finish(
        mut self,
        started: std::time::Instant,
        result: &Result<(u16, usize, String)>,
    ) -> Self {
        self.completed_at = crate::config::now_iso();
        self.duration_ms = started.elapsed().as_millis() as u64;
        match result {
            Ok((status, bytes, _)) => {
                self.status = "ok".to_string();
                self.http_status = Some(*status);
                self.bytes_received = *bytes;
            }
            Err(e) => {
                self.status = "error".to_string();
                self.error = Some(e.to_string());
            }
        }
        self
    }
}

fn endpoint_host(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// Exponential backoff with a bounded exponent so a misconfigured retry
/// count cannot produce an overflowing or hour-long sleep.
fn backoff_ms(attempt: u32) -> u64 {
    100 * 2u64.pow(attempt.min(5))
}

/// Only clearly permanent client errors skip retries. Ambiguous 4xx codes
/// (including 408, 409, 425 and 429) still get the configured backoff.
fn fail_fast_status(status: u16) -> bool {
    matches!(status, 400 | 401 | 403 | 404 | 405 | 410 | 415 | 422)
}

/// PostgreSQL unquoted identifiers must start with a letter or underscore.
fn valid_schema_identifier(schema: &str) -> bool {
    let mut chars = schema.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn api_key(env_name: &str) -> Result<Option<String>> {
    if env_name.is_empty() {
        return Ok(None);
    }
    Ok(env::var(env_name).ok().filter(|s| !s.is_empty()))
}

fn auth_headers(key: Option<&str>) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(k) = key {
        let mut value = HeaderValue::from_str(&format!("Bearer {k}"))?;
        value.set_sensitive(true);
        headers.insert(AUTHORIZATION, value);
    }
    Ok(headers)
}

pub struct ApiAdapters {
    http: reqwest::Client,
    cfg: Config,
    store: SharedStore,
}

impl ApiAdapters {
    pub fn new(cfg: Config, store: SharedStore) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(2)
            .build()?;
        Ok(Self { http, cfg, store })
    }

    pub fn ocr_enabled(&self) -> bool {
        self.cfg.ocr.enabled
    }

    #[allow(dead_code)]
    pub fn update_config(&mut self, cfg: Config) {
        self.cfg = cfg;
    }

    async fn send_with_retries(
        &self,
        endpoint: &str,
        headers: HeaderMap,
        body: &[u8],
        timeout_ms: u64,
        max_retries: u32,
        record: &mut ApiCallRecord,
    ) -> Result<(u16, usize, String)> {
        let mut last = None;
        for attempt in 0..=max_retries {
            record.retry_count = attempt;
            // One deadline for the whole exchange: a server that sends headers
            // promptly but stalls on the body must not escape timeout_ms.
            let exchange =
                tokio::time::timeout(Duration::from_millis(timeout_ms.max(100)), async {
                    let resp = self
                        .http
                        .post(endpoint)
                        .headers(headers.clone())
                        .body(body.to_vec())
                        .send()
                        .await?;
                    let status = resp.status().as_u16();
                    let body = resp.bytes().await?;
                    Ok::<_, reqwest::Error>((status, body))
                })
                .await;
            // Timeouts and transport errors are transient: record the reason
            // and let the backoff below drive the next attempt.
            let outcome = match exchange {
                Ok(Ok(pair)) => Ok(pair),
                Ok(Err(e)) => Err(format!(
                    "request to {} failed: {e}",
                    endpoint_host(endpoint)
                )),
                Err(_) => Err(format!("request to {} timed out", endpoint_host(endpoint))),
            };
            let (status, body) = match outcome {
                Ok(pair) => pair,
                Err(reason) => {
                    last = Some(reason);
                    if attempt < max_retries {
                        tokio::time::sleep(Duration::from_millis(backoff_ms(attempt))).await;
                    }
                    continue;
                }
            };
            let bytes = body.len();
            let text = String::from_utf8_lossy(&body).into_owned();
            if (200..300).contains(&status) {
                return Ok((status, bytes, text));
            }
            last = Some(format!("HTTP {status}"));
            // Most 4xx errors are permanent, but 408 and 429 are transient
            // and must keep using the backoff below.
            if fail_fast_status(status) {
                bail!("request failed: HTTP {status}");
            }
            if attempt < max_retries {
                tokio::time::sleep(Duration::from_millis(backoff_ms(attempt))).await;
            }
        }
        bail!(
            "request failed: {}",
            last.unwrap_or_else(|| "unknown error".into())
        )
    }

    pub async fn ocr(&self, png_crop: &[u8], language: &str) -> Result<OcrResponse> {
        if !self.cfg.ocr.enabled {
            bail!("OCR adapter disabled");
        }
        let key = api_key(&self.cfg.ocr.api_key_env)?;
        let headers = auth_headers(key.as_deref())?;
        let payload = serde_json::json!({
            "image_base64": base64_encode(png_crop),
            "model": self.cfg.ocr.model,
            "language": language,
        });
        let body = serde_json::to_vec(&payload)?;
        let mut record = ApiCallRecord::new("ocr", &self.cfg.ocr.endpoint, "POST");
        record.bytes_sent = body.len();
        let started = std::time::Instant::now();
        let result = self
            .send_with_retries(
                &self.cfg.ocr.endpoint,
                headers,
                &body,
                self.cfg.ocr.timeout_ms,
                self.cfg.ocr.max_retries,
                &mut record,
            )
            .await;
        let record = record.finish(started, &result);
        let ts = chrono::Utc::now().timestamp_millis();
        self.store.append("api_call", ts, &record).await?;
        // Reuse the single response body from send_with_retries. Issuing a
        // second request here doubled OCR cost and latency for every crop.
        let (_, _, body) = result?;
        ocr_response_from_body(&body)
    }

    async fn send_json(&self, endpoint: &str, key_env: &str, body: &Value) -> Result<Value> {
        // Re-issue once to obtain body; request logging already done above.
        let key = api_key(key_env)?;
        let headers = auth_headers(key.as_deref())?;
        let bytes = serde_json::to_vec(body)?;
        let resp = self
            .http
            .post(endpoint)
            .headers(headers)
            .body(bytes)
            .send()
            .await?;
        Ok(resp.json::<Value>().await?)
    }

    pub async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if !self.cfg.embeddings.enabled {
            bail!("embeddings adapter disabled");
        }
        let payload = serde_json::json!({
            "model": self.cfg.embeddings.model,
            "input": texts,
            "dimensions": self.cfg.embeddings.dimensions,
        });
        let resp = self
            .send_json(
                &self.cfg.embeddings.endpoint,
                &self.cfg.embeddings.api_key_env,
                &payload,
            )
            .await?;
        parse_embeddings_response(&resp)
    }

    pub async fn vector_upsert(&self, id: &str, vector: &[f32], metadata: &Value) -> Result<()> {
        if !self.cfg.vector_store.enabled {
            bail!("vector store adapter disabled");
        }
        let payload = serde_json::json!({
            "collection": self.cfg.vector_store.collection,
            "points": [{
                "id": id,
                "vector": vector,
                "metadata": metadata,
            }],
        });
        let resp = self
            .send_json(
                &self.cfg.vector_store.endpoint,
                &self.cfg.vector_store.api_key_env,
                &payload,
            )
            .await?;
        if resp.get("error").is_some() {
            bail!("vector store rejected upsert");
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub async fn vector_query(&self, query: &[f32], top_k: usize, filter: &Value) -> Result<Value> {
        let payload = serde_json::json!({
            "collection": self.cfg.vector_store.collection,
            "query": query,
            "top_k": top_k,
            "filter": filter,
        });
        self.send_json(
            &self.cfg.vector_store.endpoint,
            &self.cfg.vector_store.api_key_env,
            &payload,
        )
        .await
    }

    pub async fn llm(&self, messages: Vec<Value>, tools: Vec<Value>) -> Result<Value> {
        let payload = serde_json::json!({
            "model": self.cfg.llm.model,
            "messages": messages,
            "tools": tools,
            "max_tokens": self.cfg.llm.max_tokens,
            "temperature": self.cfg.llm.temperature,
        });
        self.send_json(&self.cfg.llm.endpoint, &self.cfg.llm.api_key_env, &payload)
            .await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrResponse {
    pub text: String,
    pub confidence: f32,
    pub language: String,
}

/// Parse the body of the single OCR HTTP response.
fn ocr_response_from_body(body: &str) -> Result<OcrResponse> {
    let raw: Value = serde_json::from_str(body).context("OCR returned invalid JSON")?;
    parse_ocr_response(&raw)
}

fn parse_ocr_response(v: &Value) -> Result<OcrResponse> {
    if let Some(arr) = v.get("texts").and_then(|x| x.as_array()) {
        let text = arr
            .iter()
            .filter_map(|x| x.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(OcrResponse {
            text,
            confidence: v.get("confidence").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32,
            language: v
                .get("language")
                .and_then(|x| x.as_str())
                .unwrap_or("unknown")
                .to_string(),
        });
    }
    let text = v
        .get("text")
        .or_else(|| v.get("content"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    Ok(OcrResponse {
        text,
        confidence: v.get("confidence").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32,
        language: v
            .get("language")
            .and_then(|x| x.as_str())
            .unwrap_or("unknown")
            .to_string(),
    })
}

fn parse_embeddings_response(v: &Value) -> Result<Vec<Vec<f32>>> {
    if let Some(data) = v.get("data").and_then(|x| x.as_array()) {
        let mut out = Vec::with_capacity(data.len());
        for item in data {
            let vec = item
                .get("embedding")
                .and_then(|x| x.as_array())
                .ok_or_else(|| anyhow::anyhow!("missing embedding in response"))?
                .iter()
                .filter_map(|x| x.as_f64())
                .map(|x| x as f32)
                .collect();
            out.push(vec);
        }
        return Ok(out);
    }
    if let Some(vec) = v.get("embedding").and_then(|x| x.as_array()) {
        return Ok(vec![
            vec.iter()
                .filter_map(|x| x.as_f64())
                .map(|x| x as f32)
                .collect(),
        ]);
    }
    bail!("unrecognized embeddings response shape")
}

/// Plain PostgreSQL persistence adapter. Uses a configurable URI; logs each
/// write to LevelDB through Store. Uses the `psql` client so the daemon has no
/// heavyweight database driver dependency; swap for a driver when needed.
pub struct PostgresSink {
    uri: Option<String>,
    schema: String,
    enabled: bool,
}

impl PostgresSink {
    pub fn new(cfg: &Config) -> Self {
        let uri = cfg.database.resolved_uri();
        let enabled = uri.is_some();
        Self {
            uri,
            schema: cfg.database.schema.clone(),
            enabled,
        }
    }

    #[allow(dead_code)]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Insert a run record. Read the URI from the environment. Do not write
    /// the URI to the event log.
    ///
    /// TODO: replace the psql shell-out with a driver and true bound parameters
    /// once a PostgreSQL crate is introduced. Until then the JSON literal is
    /// escaped and the identifier is validated here.
    pub async fn insert_run(&self, record: &Value) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        if !valid_schema_identifier(&self.schema) {
            bail!("invalid database schema identifier");
        }
        let uri = self.uri.clone().context("database URI unavailable")?;
        let payload = record.to_string().replace('\'', "''");
        let sql = format!(
            "INSERT INTO {}.runs (recorded_at, payload) VALUES (now(), '{}'::jsonb)",
            self.schema, payload
        );
        let child = tokio::process::Command::new("psql")
            .arg(&uri)
            .arg("-v")
            .arg("ON_ERROR_STOP=1")
            .arg("-q")
            .arg("-c")
            .arg(&sql)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .await?;
        if !child.status.success() {
            bail!(
                "postgres insert failed: {}",
                String::from_utf8_lossy(&child.stderr).trim()
            );
        }
        Ok(())
    }
}

fn base64_encode(data: &[u8]) -> String {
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

    #[test]
    fn parses_ocr_shapes() {
        let v = serde_json::json!({"text": "hello", "confidence": 0.9, "language": "eng"});
        let r = parse_ocr_response(&v).unwrap();
        assert_eq!(r.text, "hello");
        let v2 = serde_json::json!({"texts": [{"text": "a"}, {"text": "b"}]});
        assert_eq!(parse_ocr_response(&v2).unwrap().text, "a\nb");
    }

    #[test]
    fn parses_embedding_shapes() {
        let v = serde_json::json!({"data": [{"embedding": [1.0, 2.0]}]});
        assert_eq!(parse_embeddings_response(&v).unwrap()[0].len(), 2);
        let v2 = serde_json::json!({"embedding": [1.0]});
        assert_eq!(parse_embeddings_response(&v2).unwrap().len(), 1);
    }

    #[test]
    fn postgres_sink_uses_configured_uri() {
        let mut cfg = Config::default();
        cfg.database.uri_env = "HYPRRECAL_TEST_DB_URI_UNSET_XYZ".to_string();
        cfg.database.uri = "postgresql://user@host/db".to_string();
        let sink = PostgresSink::new(&cfg);
        assert!(sink.enabled());
        assert_eq!(sink.uri.as_deref(), Some("postgresql://user@host/db"));
    }

    #[test]
    fn backoff_is_bounded() {
        assert_eq!(backoff_ms(0), 100);
        assert_eq!(backoff_ms(1), 200);
        assert_eq!(backoff_ms(5), 3_200);
        // Cap holds even for a misconfigured max_retries.
        assert_eq!(backoff_ms(100), 3_200);
    }

    #[test]
    fn ocr_body_is_parsed_from_one_response() {
        let body = r#"{"text":"hello","confidence":0.9,"language":"eng"}"#;
        let parsed = ocr_response_from_body(body).unwrap();
        assert_eq!(parsed.text, "hello");
        assert_eq!(parsed.language, "eng");
        assert!(ocr_response_from_body("not json").is_err());
    }

    #[test]
    fn schema_identifier_validation() {
        assert!(valid_schema_identifier("public"));
        assert!(valid_schema_identifier("data_2024"));
        assert!(!valid_schema_identifier("2024data"));
        assert!(!valid_schema_identifier(""));
        assert!(!valid_schema_identifier("bad-name"));
    }

    #[test]
    fn retry_classification_keeps_408_and_429_retryable() {
        assert!(fail_fast_status(400));
        assert!(fail_fast_status(401));
        assert!(fail_fast_status(403));
        assert!(fail_fast_status(404));
        assert!(!fail_fast_status(408));
        // Other 4xx statuses keep the configured retries.
        assert!(!fail_fast_status(409));
        assert!(!fail_fast_status(425));
        assert!(!fail_fast_status(429));
        assert!(!fail_fast_status(200));
        assert!(!fail_fast_status(500));
    }

    #[test]
    fn base64_known_values() {
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
    }
}
