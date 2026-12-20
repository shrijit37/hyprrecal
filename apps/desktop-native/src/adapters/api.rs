//! HTTP adapters for OCR, embeddings, vector store, LLM, and PostgreSQL.
//!
//! All adapters:
//! - read API keys through the `SecretSource` port (never from config/logging)
//! - enforce timeouts and bounded retries
//! - log every request/response (redacted) to LevelDB via the caller
//! - never block the capture loop (called from a separate worker task)

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;

use crate::adapters::runtime::SystemClock;
use crate::daemon::config::Config;
use crate::daemon::ports::{
    Clock, EmbeddingClient, EmbeddingResponse, LlmClient, OcrClient, OcrResponse, RunSink,
    SecretSource, SharedStore, VectorSink,
};

/// Hard cap for every HTTP response body. Keeps a hostile endpoint from
/// exhausting daemon memory.
const MAX_RESPONSE_BYTES: usize = 10 * 1024 * 1024;

/// Dollar-quote a JSON payload with a tag that cannot occur inside it. A plain
/// single-quoted literal is unsafe here: backslashes remain active escapes
/// when standard-conforming strings are enabled.
fn dollar_quoted_literal(json: &str) -> String {
    let mut tag = "hyprrecal_json".to_string();
    while json.contains(&format!("${tag}$")) {
        tag.push('_');
    }
    format!("${tag}${json}${tag}$")
}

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
    fn new(adapter: &str, endpoint: &str, method: &str, clock: &dyn Clock) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            adapter: adapter.to_string(),
            endpoint_host: endpoint_host(endpoint),
            method: method.to_string(),
            started_at: clock.now_iso(),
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
        clock: &dyn Clock,
    ) -> Self {
        self.completed_at = clock.now_iso();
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

/// Redact an endpoint to its host (and port). Never persist userinfo or query
/// strings: both can carry API keys.
fn endpoint_host(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(parsed) => {
            let host = parsed.host_str().unwrap_or("<unknown>");
            match parsed.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_string(),
            }
        }
        Err(_) => "<invalid-endpoint>".to_string(),
    }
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

/// Error text safe to persist: redacted host plus a generic reason class,
/// never the full URL or the underlying error's Display text.
fn failed_request_message(endpoint: &str, reason: &str) -> String {
    format!("request to {} failed ({reason})", endpoint_host(endpoint))
}

/// Classify transport failures without exposing URLs or credentials.
fn transport_error_reason(error: &anyhow::Error) -> &'static str {
    if let Some(re) = error.downcast_ref::<reqwest::Error>() {
        if re.is_timeout() {
            return "timeout";
        }
        if re.is_connect() {
            return "connect";
        }
        if re.is_body() {
            return "body read";
        }
        if re.is_decode() {
            return "decode";
        }
    }
    let text = error.to_string();
    if text.contains("too large") || text.contains("exceeds") {
        return "body too large";
    }
    "transport"
}

fn body_exceeds_limit(current: usize, additional: usize, limit: usize) -> bool {
    current.saturating_add(additional) > limit
}

/// Read a response body under a hard byte cap, including a Content-Length
/// pre-check. A compromised endpoint cannot exhaust daemon memory.
async fn read_bounded_body(resp: &mut reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    if let Some(len) = resp.content_length()
        && len as usize > limit
    {
        bail!("response body too large: {len} bytes");
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if body_exceeds_limit(out.len(), chunk.len(), limit) {
            bail!("response body exceeds {limit} bytes");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// API-key lookup through the secret-source port.
fn api_key(secrets: &dyn SecretSource, env_name: &str) -> Option<String> {
    if env_name.is_empty() {
        return None;
    }
    secrets.get(env_name).filter(|s| !s.is_empty())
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
    /// Shared with the daemon pipeline. A config reload updates every
    /// adapter that reads this receiver.
    config_rx: watch::Receiver<Config>,
    store: SharedStore,
    secrets: Arc<dyn SecretSource>,
    clock: Arc<dyn Clock>,
    data_dir: std::path::PathBuf,
}

impl ApiAdapters {
    pub fn new(
        cfg: Config,
        store: SharedStore,
        secrets: Arc<dyn SecretSource>,
        data_dir: std::path::PathBuf,
    ) -> Result<Self> {
        let http = crate::adapters::runtime::http_client(30_000)?;
        // Without an external sender the receiver keeps the startup value.
        let (_tx, config_rx) = watch::channel(cfg);
        Ok(Self {
            http,
            config_rx,
            store,
            secrets,
            clock: Arc::new(SystemClock),
            data_dir,
        })
    }

    /// Follow daemon config reloads through the pipeline's watch channel.
    pub fn with_config(mut self, config_rx: watch::Receiver<Config>) -> Self {
        self.config_rx = config_rx;
        self
    }

    /// Inject the clock too, so tests can make `api_call` timestamps
    /// deterministic.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Current config snapshot. A reload replaces it in place.
    fn cfg(&self) -> Config {
        self.config_rx.borrow().clone()
    }

    pub fn ocr_enabled(&self) -> bool {
        self.cfg().ocr.enabled
    }

    pub fn embeddings_enabled(&self) -> bool {
        self.cfg().embeddings.enabled
    }

    pub fn vector_store_enabled(&self) -> bool {
        self.cfg().vector_store.enabled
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
                    let mut resp = self
                        .http
                        .post(endpoint)
                        .headers(headers.clone())
                        .body(body.to_vec())
                        .send()
                        .await?;
                    let status = resp.status().as_u16();
                    let body = read_bounded_body(&mut resp, MAX_RESPONSE_BYTES).await?;
                    Ok::<_, anyhow::Error>((status, body))
                })
                .await;
            // Timeouts and transport errors are transient: record a redacted
            // reason and let the backoff below drive the next attempt.
            let outcome = match exchange {
                Ok(Ok(pair)) => Ok(pair),
                Ok(Err(e)) => Err(failed_request_message(endpoint, transport_error_reason(&e))),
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
                bail!(
                    "request failed: {}",
                    last.unwrap_or_else(|| "unknown error".into())
                );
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
        let cfg = self.cfg();
        if !cfg.ocr.enabled {
            bail!("OCR adapter disabled");
        }
        let key = api_key(self.secrets.as_ref(), &cfg.ocr.api_key_env);
        let headers = auth_headers(key.as_deref())?;
        let payload = serde_json::json!({
            "image_base64": base64_encode(png_crop),
            "model": cfg.ocr.model,
            "language": language,
        });
        let body = serde_json::to_vec(&payload)?;
        let mut record = ApiCallRecord::new("ocr", &cfg.ocr.endpoint, "POST", self.clock.as_ref());
        record.bytes_sent = body.len();
        let started = std::time::Instant::now();
        let result = self
            .send_with_retries(
                &cfg.ocr.endpoint,
                headers,
                &body,
                cfg.ocr.timeout_ms,
                cfg.ocr.max_retries,
                &mut record,
            )
            .await;
        let record = record.finish(started, &result, self.clock.as_ref());
        let ts = self.clock.now_ms();
        let payload = serde_json::to_value(&record)?;
        self.store.append_json("api_call", ts, &payload).await?;
        // Reuse the single response body from send_with_retries. Issuing a
        // second request here doubled OCR cost and latency for every crop.
        let (_, _, body) = result?;
        let OcrResponseBody {
            text,
            confidence,
            language,
        } = ocr_response_from_body(&body)?;
        Ok(OcrResponse {
            model_id: cfg.ocr.model.clone(),
            text,
            confidence,
            language,
        })
    }

    async fn send_json(&self, endpoint: &str, key_env: &str, body: &Value) -> Result<Value> {
        let key = api_key(self.secrets.as_ref(), key_env);
        let headers = auth_headers(key.as_deref())?;
        let bytes = serde_json::to_vec(body)?;
        // One deadline for the whole exchange: send, bounded body read and
        // JSON parse. A slow body cannot hang the worker indefinitely.
        let value = tokio::time::timeout(Duration::from_secs(30), async {
            let mut resp = self
                .http
                .post(endpoint)
                .headers(headers)
                .body(bytes)
                .send()
                .await?;
            let bounded = read_bounded_body(&mut resp, MAX_RESPONSE_BYTES).await?;
            let parsed = serde_json::from_slice::<Value>(&bounded)?;
            Ok::<_, anyhow::Error>(parsed)
        })
        .await
        .context("request timed out")??;
        Ok(value)
    }

    pub async fn embed(&self, texts: &[String]) -> Result<EmbeddingResponse> {
        let cfg = self.cfg();
        if !cfg.embeddings.enabled {
            bail!("embeddings adapter disabled");
        }
        let payload = serde_json::json!({
            "model": cfg.embeddings.model,
            "input": texts,
            "dimensions": cfg.embeddings.dimensions,
        });
        let resp = self
            .send_json(
                &cfg.embeddings.endpoint,
                &cfg.embeddings.api_key_env,
                &payload,
            )
            .await?;
        Ok(EmbeddingResponse {
            model_id: cfg.embeddings.model.clone(),
            vectors: parse_embeddings_response(&resp)?,
        })
    }

    pub async fn vector_upsert(&self, id: &str, vector: &[f32], metadata: &Value) -> Result<()> {
        let cfg = self.cfg();
        if !cfg.vector_store.enabled {
            bail!("vector store adapter disabled");
        }
        if cfg.vector_store.adapter == "local" {
            let record = crate::adapters::vector::VectorRecord {
                id: id.to_string(),
                vector: vector.to_vec(),
                metadata: metadata.clone(),
                created_at_ms: self.clock.now_ms(),
            };
            return crate::adapters::vector::upsert_local(
                &crate::adapters::vector::path_in(&self.data_dir(), &cfg.vector_store.collection),
                &record,
            )
            .await;
        }
        let payload = serde_json::json!({
            "collection": cfg.vector_store.collection,
            "points": [{
                "id": id,
                "vector": vector,
                "metadata": metadata,
            }],
        });
        let resp = self
            .send_json(
                &cfg.vector_store.endpoint,
                &cfg.vector_store.api_key_env,
                &payload,
            )
            .await?;
        if resp.get("error").is_some() {
            bail!("vector store rejected upsert");
        }
        Ok(())
    }

    pub async fn llm(&self, messages: Vec<Value>, tools: Vec<Value>) -> Result<Value> {
        let cfg = self.cfg();
        let payload = serde_json::json!({
            "model": cfg.llm.model,
            "messages": messages,
            "tools": tools,
            "max_tokens": cfg.llm.max_tokens,
            "temperature": cfg.llm.temperature,
        });
        self.send_json(&cfg.llm.endpoint, &cfg.llm.api_key_env, &payload)
            .await
    }

    fn data_dir(&self) -> std::path::PathBuf {
        self.data_dir.clone()
    }
}

#[async_trait]
impl OcrClient for ApiAdapters {
    fn ocr_enabled(&self) -> bool {
        ApiAdapters::ocr_enabled(self)
    }

    fn model_id(&self) -> String {
        self.cfg().ocr.model.clone()
    }

    async fn ocr(&self, png_crop: &[u8], language: &str) -> Result<OcrResponse> {
        ApiAdapters::ocr(self, png_crop, language).await
    }
}

#[async_trait]
impl EmbeddingClient for ApiAdapters {
    fn embeddings_enabled(&self) -> bool {
        ApiAdapters::embeddings_enabled(self)
    }

    fn model_id(&self) -> String {
        self.cfg().embeddings.model.clone()
    }

    async fn embed(&self, texts: &[String]) -> Result<EmbeddingResponse> {
        ApiAdapters::embed(self, texts).await
    }
}

#[async_trait]
impl VectorSink for ApiAdapters {
    fn vector_store_enabled(&self) -> bool {
        ApiAdapters::vector_store_enabled(self)
    }

    async fn upsert(&self, id: &str, vector: &[f32], metadata: &Value) -> Result<()> {
        ApiAdapters::vector_upsert(self, id, vector, metadata).await
    }
}

#[async_trait]
impl LlmClient for ApiAdapters {
    async fn llm(&self, messages: Vec<Value>, tools: Vec<Value>) -> Result<Value> {
        ApiAdapters::llm(self, messages, tools).await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrResponseBody {
    pub text: String,
    pub confidence: f32,
    pub language: String,
}

/// Parse the body of the single OCR HTTP response.
fn ocr_response_from_body(body: &str) -> Result<OcrResponseBody> {
    let raw: Value = serde_json::from_str(body).context("OCR returned invalid JSON")?;
    Ok(parse_ocr_response(&raw))
}

fn parse_ocr_response(v: &Value) -> OcrResponseBody {
    if let Some(arr) = v.get("texts").and_then(|x| x.as_array()) {
        let text = arr
            .iter()
            .filter_map(|x| x.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
        return OcrResponseBody {
            text,
            confidence: v.get("confidence").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32,
            language: v
                .get("language")
                .and_then(|x| x.as_str())
                .unwrap_or("unknown")
                .to_string(),
        };
    }
    let text = v
        .get("text")
        .or_else(|| v.get("content"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    OcrResponseBody {
        text,
        confidence: v.get("confidence").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32,
        language: v
            .get("language")
            .and_then(|x| x.as_str())
            .unwrap_or("unknown")
            .to_string(),
    }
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

/// Convert a libpq connection URI into PG* variables. The child process then
/// receives credentials through its environment, never through argv.
fn pg_env_from_uri(uri: &str) -> Result<Vec<(String, String)>> {
    let rest = uri
        .strip_prefix("postgresql://")
        .or_else(|| uri.strip_prefix("postgres://"))
        .ok_or_else(|| anyhow!("database URI must use postgres:// or postgresql://"))?;
    // Split the query first: a path-less URI such as host?sslmode=require
    // would otherwise absorb its query into the authority.
    let (without_query, query) = rest.split_once('?').unwrap_or((rest, ""));
    // A path-less URI is valid for libpq; it defaults the database name.
    let (authority, database) = without_query.split_once('/').unwrap_or((without_query, ""));
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, authority),
    };

    let mut out = Vec::new();
    if let Some(userinfo) = userinfo {
        let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
        out.push(("PGUSER".to_string(), percent_decode(user)));
        if !password.is_empty() {
            out.push(("PGPASSWORD".to_string(), percent_decode(password)));
        }
    }
    if !hostport.is_empty() {
        let (host, port) = if let Some(inner) = hostport.strip_prefix('[') {
            // Bracketed IPv6: only split the port after the closing bracket.
            if let Some((h, p)) = inner.split_once("]:")
                && !p.is_empty()
                && p.chars().all(|c| c.is_ascii_digit())
            {
                (h, Some(p))
            } else {
                (inner.strip_suffix(']').unwrap_or(inner), None)
            }
        } else {
            match hostport.rsplit_once(':') {
                Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
                    (h, Some(p))
                }
                _ => (hostport, None),
            }
        };
        if !host.is_empty() {
            out.push(("PGHOST".to_string(), percent_decode(host)));
        }
        if let Some(port) = port {
            out.push(("PGPORT".to_string(), port.to_string()));
        }
    }
    if !database.is_empty() {
        out.push(("PGDATABASE".to_string(), percent_decode(database)));
    }
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let pg_key = match key {
            "sslmode" => "PGSSLMODE",
            "sslrootcert" => "PGSSLROOTCERT",
            "connect_timeout" => "PGCONNECT_TIMEOUT",
            // Never forward `options`: it can inject arbitrary connection
            // settings through PGOPTIONS.
            _ => continue,
        };
        out.push((pg_key.to_string(), percent_decode(value)));
    }
    Ok(out)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Forward-only migrations, embedded so the packaged app carries them.
/// Every migration must be idempotent: versions are recorded after running.
const MIGRATIONS: &[(i32, &str)] = &[(1, include_str!("../../migrations/0001_runs.sql"))];

/// Plain PostgreSQL persistence adapter. Uses a configurable URI; logs each
/// write to LevelDB through Store. Uses the `psql` client so the daemon has no
/// heavyweight database driver dependency; swap for a driver when needed.
pub struct PostgresSink {
    uri: Option<String>,
    schema: String,
    enabled: bool,
}

impl PostgresSink {
    /// Build from a config plus the composition root's resolved database URI
    /// (the `uri_env` lookup happens once, through the secret source).
    pub fn new(cfg: &Config, resolved_uri: Option<String>) -> Self {
        let enabled = resolved_uri.is_some();
        Self {
            uri: resolved_uri,
            schema: cfg.database.schema.clone(),
            enabled,
        }
    }

    /// Convenience for callers that only have the config document: the
    /// configured `database.uri` field with no env override.
    pub fn from_config(cfg: &Config) -> Self {
        Self::new(cfg, cfg.database.configured_uri())
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Create the schema and apply every pending migration exactly once.
    /// A no-op when no database is configured.
    pub async fn migrate(&self) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        if !valid_schema_identifier(&self.schema) {
            bail!("invalid database schema identifier");
        }
        let mut script = format!(
            "CREATE SCHEMA IF NOT EXISTS {schema};\n\
             CREATE TABLE IF NOT EXISTS {schema}.schema_migrations (\n\
                 version integer PRIMARY KEY,\n\
                 applied_at timestamptz NOT NULL DEFAULT now()\n\
             );\n",
            schema = self.schema
        );
        for (version, sql) in MIGRATIONS {
            script.push_str(&render_migration(sql, &self.schema));
            script.push_str(&format!(
                "INSERT INTO {}.schema_migrations (version) VALUES ({version}) ON CONFLICT DO NOTHING;\n",
                self.schema
            ));
        }
        // One transaction: a failed migration leaves no partial schema.
        self.run_psql(&script, true).await
    }

    /// Insert a run record. Read the URI from the environment. Do not write
    /// the URI to the event log.
    pub async fn insert_run(&self, record: &Value) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        if !valid_schema_identifier(&self.schema) {
            bail!("invalid database schema identifier");
        }
        let sql = format!(
            "INSERT INTO {}.runs (recorded_at, payload) VALUES (now(), {}::jsonb)",
            self.schema,
            dollar_quoted_literal(&record.to_string())
        );
        self.run_psql(&sql, false).await
    }

    /// Run `sql` through psql. The URI goes in the environment, never argv;
    /// the password is redacted from any error text.
    async fn run_psql(&self, sql: &str, single_transaction: bool) -> Result<()> {
        let uri = self.uri.clone().context("database URI unavailable")?;
        let pg_env = pg_env_from_uri(&uri)?;
        let mut cmd = tokio::process::Command::new("psql");
        cmd.arg("-v").arg("ON_ERROR_STOP=1").arg("-q");
        if single_transaction {
            cmd.arg("-1");
        }
        cmd.arg("-c")
            .arg(sql)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        // Drop ambient PG* settings so omitted URI fields cannot fall back to
        // credentials or hosts from the daemon's own environment.
        for (key, _) in std::env::vars() {
            if key.starts_with("PG") {
                cmd.env_remove(&key);
            }
        }
        for (key, value) in &pg_env {
            cmd.env(key, value);
        }
        let child = cmd.output().await?;
        if !child.status.success() {
            let mut message = String::from_utf8_lossy(&child.stderr).trim().to_string();
            // Redact the credential only; scrubbing short values such as a
            // port would corrupt unrelated diagnostic text.
            for (key, value) in &pg_env {
                if key == "PGPASSWORD" && !value.is_empty() {
                    message = message.replace(value, "[redacted]");
                }
            }
            bail!("postgres command failed: {message}");
        }
        Ok(())
    }
}

#[async_trait]
impl RunSink for PostgresSink {
    async fn insert_run(&self, record: &Value) -> Result<()> {
        PostgresSink::insert_run(self, record).await
    }
}

/// Fill the schema placeholder of a migration. The schema is validated
/// before this runs, so the result is a plain identifier.
fn render_migration(sql: &str, schema: &str) -> String {
    sql.replace("{{schema}}", schema)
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
        let r = parse_ocr_response(&v);
        assert_eq!(r.text, "hello");
        let v2 = serde_json::json!({"texts": [{"text": "a"}, {"text": "b"}]});
        assert_eq!(parse_ocr_response(&v2).text, "a\nb");
    }

    #[test]
    fn parses_embedding_shapes() {
        let v = serde_json::json!({"data": [{"embedding": [1.0, 2.0]}]});
        assert_eq!(parse_embeddings_response(&v).unwrap()[0].len(), 2);
        let v2 = serde_json::json!({"embedding": [1.0]});
        assert_eq!(parse_embeddings_response(&v2).unwrap().len(), 1);
    }

    #[test]
    fn dollar_quoting_handles_backslashes_and_quotes() {
        let json = r#"{"title":"O'Brien \\'; DROP TABLE runs;--"}"#;
        let literal = dollar_quoted_literal(json);
        assert!(literal.starts_with("$hyprrecal_json$"));
        assert!(literal.ends_with("$hyprrecal_json$"));
        assert!(literal.contains(json));

        let collision = "value $hyprrecal_json$ inside";
        let escaped = dollar_quoted_literal(collision);
        assert!(escaped.starts_with("$hyprrecal_json_$"));
        assert!(escaped.ends_with("$hyprrecal_json_$"));
    }

    #[test]
    fn response_body_limit_is_enforced() {
        assert!(!body_exceeds_limit(
            0,
            MAX_RESPONSE_BYTES,
            MAX_RESPONSE_BYTES
        ));
        assert!(body_exceeds_limit(
            0,
            MAX_RESPONSE_BYTES + 1,
            MAX_RESPONSE_BYTES
        ));
        assert!(body_exceeds_limit(
            MAX_RESPONSE_BYTES,
            1,
            MAX_RESPONSE_BYTES
        ));
        assert!(body_exceeds_limit(usize::MAX, 10, MAX_RESPONSE_BYTES));
    }

    #[tokio::test]
    async fn config_reload_updates_shared_adapters() {
        let dir = tempfile::tempdir().unwrap();
        let store: SharedStore =
            Arc::new(crate::adapters::store::Store::open(&dir.path().join("leveldb")).unwrap());
        let mut cfg = Config::default();
        cfg.ocr.enabled = false;
        let (tx, rx) = tokio::sync::watch::channel(cfg.clone());
        let adapter = ApiAdapters::new(
            cfg.clone(),
            store,
            Arc::new(crate::adapters::runtime::MapSecrets::default()),
            dir.path().to_path_buf(),
        )
        .unwrap()
        .with_config(rx);
        assert!(!adapter.ocr_enabled());
        cfg.ocr.enabled = true;
        tx.send(cfg).unwrap();
        // The adapter must follow the pipeline's reload, not its startup copy.
        assert!(adapter.ocr_enabled());
    }

    #[test]
    fn endpoint_errors_are_redacted() {
        let message = failed_request_message("https://host/ocr?token=supersecret", "connect");
        assert!(message.contains("host"));
        assert!(message.contains("connect"));
        assert!(!message.contains("token"));
        assert!(!message.contains("supersecret"));

        let with_userinfo =
            failed_request_message("https://svc:secret@ocr.internal/v1", "transport");
        assert!(with_userinfo.contains("ocr.internal"));
        assert!(!with_userinfo.contains("secret"));

        let pathless = failed_request_message("https://host?token=supersecret", "timeout");
        assert!(pathless.contains("host"));
        assert!(!pathless.contains("supersecret"));
    }

    #[test]
    fn pg_env_parses_bracketed_ipv6() {
        let with_port = pg_env_from_uri("postgresql://[::1]:5432/db").unwrap();
        assert!(with_port.contains(&("PGHOST".to_string(), "::1".to_string())));
        assert!(with_port.contains(&("PGPORT".to_string(), "5432".to_string())));
        let without_port = pg_env_from_uri("postgresql://[::1]/db").unwrap();
        assert!(without_port.contains(&("PGHOST".to_string(), "::1".to_string())));
    }

    #[test]
    fn pg_env_accepts_pathless_uri() {
        let env = pg_env_from_uri("postgresql://db.example").unwrap();
        assert!(env.contains(&("PGHOST".to_string(), "db.example".to_string())));
        assert!(!env.iter().any(|(key, _)| key == "PGDATABASE"));

        let with_query = pg_env_from_uri("postgresql://db.example?sslmode=require").unwrap();
        assert!(with_query.contains(&("PGHOST".to_string(), "db.example".to_string())));
        assert!(with_query.contains(&("PGSSLMODE".to_string(), "require".to_string())));

        // PGOPTIONS must not be populated from untrusted URI parameters.
        let with_options =
            pg_env_from_uri("postgresql://db.example/db?options=-c%20role=admin").unwrap();
        assert!(!with_options.iter().any(|(key, _)| key == "PGOPTIONS"));
    }

    #[test]
    fn pg_env_keeps_credentials_out_of_argv() {
        let env = pg_env_from_uri("postgresql://alice:s3cret@db.example:5432/mydb?sslmode=require")
            .unwrap();
        assert!(env.contains(&("PGUSER".to_string(), "alice".to_string())));
        assert!(env.contains(&("PGPASSWORD".to_string(), "s3cret".to_string())));
        assert!(env.contains(&("PGHOST".to_string(), "db.example".to_string())));
        assert!(env.contains(&("PGPORT".to_string(), "5432".to_string())));
        assert!(env.contains(&("PGDATABASE".to_string(), "mydb".to_string())));
        assert!(env.contains(&("PGSSLMODE".to_string(), "require".to_string())));
        assert!(pg_env_from_uri("not-a-uri").is_err());
    }

    #[test]
    fn migrations_are_ordered_and_idempotent_sql() {
        assert_eq!(MIGRATIONS.first().map(|(v, _)| *v), Some(1));
        for pair in MIGRATIONS.windows(2) {
            assert!(pair[1].0 > pair[0].0, "migration versions ascend");
        }
        let all: String = MIGRATIONS.iter().map(|(_, sql)| *sql).collect();
        assert!(all.contains("CREATE TABLE IF NOT EXISTS"));
        assert!(all.contains("runs_recorded_at_idx"));
        assert!(all.contains("runs_status_idx"));
    }

    #[test]
    fn migrations_render_only_a_validated_schema() {
        let sql = render_migration(MIGRATIONS[0].1, "hyprrecal");
        assert!(sql.contains("hyprrecal.runs"));
        assert!(!sql.contains("{{schema}}"));
        assert!(valid_schema_identifier("hyprrecal"));
        assert!(!valid_schema_identifier("bad; DROP TABLE runs"));
        assert!(!valid_schema_identifier("1starts_with_digit"));
        assert!(!valid_schema_identifier(""));
    }

    #[test]
    fn postgres_sink_uses_configured_uri() {
        let mut cfg = Config::default();
        cfg.database.uri = "postgresql://user@host/db".to_string();
        let sink = PostgresSink::from_config(&cfg);
        assert!(sink.enabled());
        assert_eq!(sink.uri.as_deref(), Some("postgresql://user@host/db"));

        // The composition root passes the env-resolved URI; config alone is
        // not read from the environment anymore.
        let disabled = PostgresSink::new(&cfg, None);
        assert!(!disabled.enabled());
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
