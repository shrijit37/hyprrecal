//! Stdio MCP server exposing HyprRecal's local screen memory to external
//! agent clients.
//!
//! The server speaks JSON-RPC 2.0 over stdin/stdout. It is read-only with
//! respect to captured data: tools search canonical capture records, return
//! stored screenshot references, list summaries and inferred projects, and
//! report advisory memory insights. Tombstoned captures stay hidden because
//! every capture tool reads through [`crate::daemon::records`].
//!
//! Events come from the running daemon's local IPC snapshot when available,
//! and otherwise from the same read-only LevelDB tail the CLI and GUI use.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    path::Path,
    time::Duration,
};

use crate::adapters::vector;
use crate::daemon::ports::SecretSource;
use crate::daemon::ports::vector_store_path;
use crate::daemon::{config::Config, insight, ipc, query, records};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Bound on one incoming JSON-RPC line.
const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Bound on the daemon snapshot response.
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
/// Bound on one outbound HTTP response for vector search.
const MAX_HTTP_BYTES: usize = 4 * 1024 * 1024;
/// Bound on events loaded into one tool call.
const MAX_EVENTS: usize = 5_000;
fn str_arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

fn u64_arg(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_i64().filter(|n| *n >= 0).map(|n| n as u64))
    })
}

fn parse_events_from_ipc(body: &str) -> Option<Vec<Value>> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    parsed
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| parsed.as_array().cloned())
}

fn read_ipc_events(cfg: &Config, data_dir: &std::path::Path) -> Option<Vec<Value>> {
    use std::os::unix::net::UnixStream;
    let path = ipc::socket_path(cfg, data_dir);
    let mut stream = UnixStream::connect(&path).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .ok()?;
    let request = format!(
        "GET /snapshot?limit={MAX_EVENTS} HTTP/1.1\r\nHost: hyprrecal\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).ok()?;
    stream.flush().ok()?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let read = stream.read(&mut buf).ok()?;
        if read == 0 {
            break;
        }
        if raw.len().saturating_add(read) > MAX_SNAPSHOT_BYTES {
            return None;
        }
        raw.extend_from_slice(&buf[..read]);
    }
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())?;
    if !(200..300).contains(&status) {
        return None;
    }
    parse_events_from_ipc(body)
}

fn load_events(cfg: &Config, data_dir: &std::path::Path) -> Result<Vec<Value>> {
    if let Some(events) = read_ipc_events(cfg, data_dir) {
        return Ok(events);
    }
    let db_path = cfg.event_log_dir_in(data_dir);
    query::query_logs_tail(&db_path, None, MAX_EVENTS)
        .context("reading the local event log (is the daemon holding the log lock?)")
}

/// Tool descriptions advertised through `tools/list`.
pub fn tool_specs() -> Vec<Value> {
    vec![
        json!({
            "name": "search_captures",
            "description": "Search visible capture records by window title, app, class, process or OCR text. Returns timestamps, context, OCR excerpts and stored screenshot paths when kept.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to match" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20 }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "get_capture",
            "description": "Read one capture record by run id, including OCR links, crop paths, window context and the stored original path when it was kept.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string", "description": "Capture run id" }
                },
                "required": ["run_id"]
            }
        }),
        json!({
            "name": "list_summaries",
            "description": "List recent work summaries (hourly, daily, weekly or custom), including curation outcomes and activity group counts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "period": { "type": "string", "description": "Optional period filter, e.g. daily" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20 }
                }
            }
        }),
        json!({
            "name": "list_projects",
            "description": "List recent project inferences with confidence, threshold and evidence.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                }
            }
        }),
        json!({
            "name": "memory_insights",
            "description": "Read advisory memory patterns such as rabbit holes, context switching and late-night work. Suggestions never modify config or projects.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20 }
                }
            }
        }),
        json!({
            "name": "query_vector",
            "description": "Search the configured vector store with an embedding of the query text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search text" },
                    "top_k": { "type": "integer", "minimum": 1, "maximum": 32 }
                },
                "required": ["query"]
            }
        }),
    ]
}

fn post_json_blocking(
    secrets: &dyn SecretSource,
    endpoint: &str,
    api_key_env: &str,
    payload: &Value,
    timeout_ms: u64,
) -> std::result::Result<Value, String> {
    if endpoint.trim().is_empty() {
        return Err("endpoint is not configured".into());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(timeout_ms.max(1_000)))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("building HTTP client: {e}"))?;
    let mut request = client.post(endpoint).json(payload);
    if !api_key_env.is_empty()
        && let Some(key) = secrets.get(api_key_env).filter(|key| !key.is_empty())
    {
        request = request.bearer_auth(key);
    }
    let mut response = request.send().map_err(|e| format!("request failed: {e}"))?;
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|len| len > MAX_HTTP_BYTES as u64)
    {
        return Err("response is too large".into());
    }
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(MAX_HTTP_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("reading response: {e}"))?;
    if bytes.len() > MAX_HTTP_BYTES {
        return Err("response is too large".into());
    }
    if !status.is_success() {
        return Err(format!("endpoint returned HTTP {status}"));
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("endpoint returned invalid JSON: {e}"))
}

fn query_vector(
    secrets: &dyn SecretSource,
    data_dir: &std::path::Path,
    cfg: &Config,
    args: &Value,
) -> std::result::Result<Value, String> {
    if !(cfg.embeddings.enabled && cfg.vector_store.enabled) {
        return Err("vector search is not configured".into());
    }
    if cfg.embeddings.endpoint.trim().is_empty() {
        return Err("embeddings.endpoint is not configured".into());
    }
    let query = str_arg(args, "query").trim();
    if query.is_empty() {
        return Err("query is required".into());
    }
    let top_k = u64_arg(args, "top_k")
        .unwrap_or(cfg.chat.top_k as u64)
        .clamp(1, 32) as usize;
    let response = post_json_blocking(
        secrets,
        &cfg.embeddings.endpoint,
        &cfg.embeddings.api_key_env,
        &json!({ "model": cfg.embeddings.model, "input": [query] }),
        cfg.embeddings.timeout_ms,
    )?;
    let vector_value = response
        .get("data")
        .and_then(Value::as_array)
        .and_then(|data| data.first())
        .and_then(|first| first.get("embedding"))
        .or_else(|| response.get("embedding"))
        .cloned()
        .ok_or_else(|| "embedding response had no vector".to_string())?;
    let query_vector: Vec<f32> = serde_json::from_value(vector_value)
        .map_err(|_| "embedding response vector was not a list of numbers".to_string())?;
    if cfg.vector_store.adapter == "local" {
        let matches = vector::query_local(
            &vector_store_path(data_dir, &cfg.vector_store.collection),
            &query_vector,
            top_k,
        )
        .map_err(|e| e.to_string())?;
        return Ok(vector::matches_json(&matches));
    }
    post_json_blocking(
        secrets,
        &cfg.vector_store.endpoint,
        &cfg.vector_store.api_key_env,
        &json!({
            "collection": cfg.vector_store.collection,
            "query": query_vector,
            "top_k": top_k,
        }),
        cfg.vector_store.timeout_ms,
    )
}

fn call_tool(
    secrets: &dyn SecretSource,
    data_dir: &std::path::Path,
    cfg: &Config,
    events: &[Value],
    name: &str,
    args: &Value,
) -> std::result::Result<Value, String> {
    match name {
        "search_captures" => {
            let query = str_arg(args, "query").trim();
            if query.is_empty() {
                return Err("query is required".into());
            }
            let limit = u64_arg(args, "limit").unwrap_or(5).clamp(1, 20) as usize;
            Ok(json!({
                "captures": insight::search_capture_events(events, query, limit),
            }))
        }
        "get_capture" => {
            let run_id = str_arg(args, "run_id").trim();
            if run_id.is_empty() {
                return Err("run_id is required".into());
            }
            insight::capture_detail(events, run_id)
                .ok_or_else(|| format!("no visible capture record for run_id {run_id}"))
        }
        "list_summaries" => {
            let limit = u64_arg(args, "limit").unwrap_or(10).clamp(1, 20) as usize;
            let period = args.get("period").and_then(Value::as_str);
            Ok(json!({
                "summaries": insight::summary_events(events, period, limit),
            }))
        }
        "list_projects" => {
            let limit = u64_arg(args, "limit").unwrap_or(10).clamp(1, 50) as usize;
            Ok(json!({
                "projects": insight::project_events(events, limit),
            }))
        }
        "memory_insights" => {
            let limit = u64_arg(args, "limit").unwrap_or(5).clamp(1, 20) as usize;
            Ok(json!({
                "insights": insight::memory_insight_events(events, limit),
            }))
        }
        "query_vector" => query_vector(secrets, data_dir, cfg, args),
        other => Err(format!("unknown tool '{other}'")),
    }
}

fn json_rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message.into() },
    })
}

fn tool_result_payload(result: std::result::Result<Value, String>) -> Value {
    match result {
        Ok(value) => {
            let text = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string());
            json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false,
            })
        }
        Err(message) => json!({
            "content": [{ "type": "text", "text": message }],
            "isError": true,
        }),
    }
}

/// Resolved dependencies for the stdio server. The composition root reads the
/// environment once and passes the resolved values in.
pub struct ServerDeps {
    pub cfg: Config,
    pub data_dir: std::path::PathBuf,
    pub secrets: std::sync::Arc<dyn SecretSource>,
}

impl ServerDeps {
    /// Compose from a config plus the resolved data directory; secrets come
    /// from the process environment (the CLI adapter).
    pub fn from_config(cfg: Config, data_dir: std::path::PathBuf) -> Self {
        Self {
            cfg,
            data_dir,
            secrets: std::sync::Arc::new(crate::adapters::runtime::EnvSecrets),
        }
    }
}

fn handle_parsed_request(
    deps: &ServerDeps,
    request: &Value,
    events_override: Option<&[Value]>,
) -> Option<Value> {
    let ServerDeps {
        cfg,
        data_dir,
        secrets,
    } = deps;
    let Some(object) = request.as_object() else {
        return Some(json_rpc_error(Value::Null, -32600, "invalid request"));
    };
    let id = object.get("id").cloned();
    let method = object.get("method").and_then(Value::as_str).unwrap_or("");
    // JSON-RPC notification or malformed notification: no response.
    id.as_ref()?;
    let id = id.unwrap_or(Value::Null);
    if method.starts_with("notifications/") {
        return None;
    }
    let params = object.get("params").cloned().unwrap_or_else(|| json!({}));
    let result = match method {
        "initialize" => {
            let protocol = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSION);
            json!({
                "protocolVersion": protocol,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "hyprrecal",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tool_specs() }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let loaded;
            let events: &[Value] = match events_override {
                Some(events) => events,
                None => match load_events(cfg, data_dir) {
                    Ok(events) => {
                        loaded = events;
                        &loaded
                    }
                    Err(error) => {
                        return Some(json_rpc_error(
                            id,
                            -32603,
                            format!("could not read local capture memory: {error}"),
                        ));
                    }
                },
            };
            tool_result_payload(call_tool(
                secrets.as_ref(),
                data_dir,
                cfg,
                events,
                name,
                &args,
            ))
        }
        other => {
            return Some(json_rpc_error(
                id,
                -32601,
                format!("method '{other}' is not supported"),
            ));
        }
    };
    Some(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }))
}

/// Test helper: build default deps from a config, then dispatch one line.
#[cfg(test)]
fn handle_line(
    cfg: &Config,
    data_dir: &std::path::Path,
    line: &str,
    events_override: Option<&[Value]>,
) -> Option<Value> {
    let deps = ServerDeps {
        cfg: cfg.clone(),
        data_dir: data_dir.to_path_buf(),
        secrets: std::sync::Arc::new(crate::adapters::runtime::MapSecrets::default()),
    };
    handle_line_with_events(&deps, line, events_override)
}

fn handle_line_with_events(
    deps: &ServerDeps,
    line: &str,
    events_override: Option<&[Value]>,
) -> Option<Value> {
    if line.len() > MAX_REQUEST_BYTES {
        return Some(json_rpc_error(Value::Null, -32600, "request too large"));
    }
    let request: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(_) => return Some(json_rpc_error(Value::Null, -32700, "parse error")),
    };
    handle_parsed_request(deps, &request, events_override)
}

pub fn run_stdio(deps: &ServerDeps) -> Result<()> {
    deps.cfg.validate()?;
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.context("reading MCP request")?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = handle_line_with_events(deps, &line, None) {
            writeln!(stdout, "{}", serde_json::to_string(&response)?)?;
            stdout.flush()?;
        }
    }
    Ok(())
}

/// Expose the read-only helpers used by tests and future transports.
pub fn summarize_events(events: &[Value]) -> usize {
    records::visible_records(events).len()
}

/// Validate a capture path for callers that want to check a kept screenshot.
pub fn path_is_absolute_string(path: &str) -> bool {
    Path::new(path).is_absolute()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{
        diff::{DiffAlgorithm, DiffStats},
        focus::{FocusInfo, WindowContext},
        records::{CaptureManifest, OriginalImage},
    };
    use serde_json::json;

    fn manifest(run_id: &str, at: &str, class: &str, title: &str) -> Value {
        serde_json::to_value(CaptureManifest {
            schema_version: 1,
            run_id: run_id.to_string(),
            captured_at: at.to_string(),
            trigger: "interval".to_string(),
            focus: FocusInfo {
                timestamp: at.to_string(),
                class: class.to_string(),
                title: title.to_string(),
                workspace_id: 1,
                workspace_name: "1".to_string(),
                pid: 1,
                ..Default::default()
            },
            window: WindowContext {
                process: Some("proc".to_string()),
                ..Default::default()
            },
            original: OriginalImage {
                width: 10,
                height: 10,
                sha256: "sha".to_string(),
                bytes: 1,
                stored: true,
                path: Some(format!("/data/frames/{run_id}.png")),
                retention_mode: "curated".to_string(),
            },
            crops: Vec::new(),
            diff: DiffStats {
                algorithm: DiffAlgorithm::AbsDiff,
                width: 10,
                height: 10,
                threshold: 12,
                changed_pixels: 10,
                changed_ratio: 0.1,
                components: 1,
                is_idle: false,
                regions: Vec::new(),
                computed_at: at.to_string(),
            },
        })
        .unwrap()
    }

    fn event(kind: &str, at: &str, payload: Value) -> Value {
        json!({"seq": 1, "timestamp": at, "event_type": kind, "payload": payload})
    }

    fn sample_events() -> Vec<Value> {
        vec![
            event(
                "capture_manifest",
                "2026-01-02T10:00:00Z",
                manifest("r1", "2026-01-02T10:00:00Z", "dev.zed.Zed", "main.rs"),
            ),
            event(
                "ocr_result",
                "2026-01-02T10:00:01Z",
                json!({"run_id": "r1", "text": "fn main hello"}),
            ),
            event(
                "summary",
                "2026-01-02T11:00:00Z",
                json!({
                    "period": "hourly",
                    "generated_at": "2026-01-02T11:00:00Z",
                    "starts_at": "2026-01-02T10:00:00Z",
                    "ends_at": "2026-01-02T11:00:00Z",
                    "content": {"summary": "Built the daemon."},
                    "model": "mock",
                    "run_count": 1,
                    "curation": {"enabled": true, "kept": 1, "deleted": 0, "skipped": 0},
                    "activity_groups": [{"app": "zed"}],
                }),
            ),
            event(
                "project_inference",
                "2026-01-02T11:00:00Z",
                json!({
                    "timestamp": "2026-01-02T11:00:00Z",
                    "name": "HyprRecal",
                    "confidence": 0.9,
                    "threshold": 0.72,
                    "accepted": true,
                    "reason": "rules",
                    "source": "rule",
                }),
            ),
            event(
                "memory_insight",
                "2026-01-02T12:00:00Z",
                json!({
                    "generated_at": "2026-01-02T12:00:00Z",
                    "patterns": [{"pattern": "rabbit_hole", "confidence": 0.8}],
                    "run_count": 10,
                    "summary_count": 1,
                    "advisory": true,
                }),
            ),
        ]
    }

    fn test_data_dir() -> std::path::PathBuf {
        std::env::temp_dir().join("hyprrecal-mcp-server-test")
    }

    fn request(method: &str, params: Value) -> String {
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string()
    }

    #[test]
    fn initializes_and_lists_tools() {
        let cfg = Config::default();
        let init = handle_line(
            &cfg,
            &test_data_dir(),
            &request("initialize", json!({"protocolVersion": "2025-06-18"})),
            None,
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(init["result"]["serverInfo"]["name"], "hyprrecal");
        assert!(init["result"]["capabilities"]["tools"].is_object());

        let list = handle_line(
            &cfg,
            &test_data_dir(),
            &request("tools/list", json!({})),
            None,
        )
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|tool| tool["name"] == "search_captures"));
        assert!(tools.iter().any(|tool| tool["name"] == "get_capture"));
        assert!(tools.iter().any(|tool| tool["name"] == "query_vector"));
        assert!(
            tools
                .iter()
                .all(|tool| tool["inputSchema"]["type"] == "object")
        );
    }

    #[test]
    fn search_and_get_capture_return_context_and_paths() {
        let cfg = Config::default();
        let events = sample_events();
        let search = handle_line(
            &cfg,
            &test_data_dir(),
            &request(
                "tools/call",
                json!({"name": "search_captures", "arguments": {"query": "hello"}}),
            ),
            Some(&events),
        )
        .unwrap();
        assert_eq!(search["result"]["isError"], false);
        let text = search["result"]["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["captures"][0]["run_id"], "r1");
        assert_eq!(
            parsed["captures"][0]["original_path"],
            "/data/frames/r1.png"
        );

        let detail = handle_line(
            &cfg,
            &test_data_dir(),
            &request(
                "tools/call",
                json!({"name": "get_capture", "arguments": {"run_id": "r1"}}),
            ),
            Some(&events),
        )
        .unwrap();
        let parsed: Value =
            serde_json::from_str(detail["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["run_id"], "r1");
        assert_eq!(parsed["ocr_text"], "fn main hello");
        assert_eq!(parsed["original"]["path"], "/data/frames/r1.png");

        let missing = handle_line(
            &cfg,
            &test_data_dir(),
            &request(
                "tools/call",
                json!({"name": "get_capture", "arguments": {"run_id": "missing"}}),
            ),
            Some(&events),
        )
        .unwrap();
        assert_eq!(missing["result"]["isError"], true);
    }

    #[test]
    fn tombstoned_capture_is_not_returned() {
        let cfg = Config::default();
        let mut events = sample_events();
        events.push(event(
            "capture_deleted",
            "2026-01-02T12:00:00Z",
            records::tombstone_payload_with(
                &crate::adapters::runtime::FixedClock(0),
                "r1",
                "original",
                "curated",
                "llm",
            ),
        ));
        let detail = handle_line(
            &cfg,
            &test_data_dir(),
            &request(
                "tools/call",
                json!({"name": "get_capture", "arguments": {"run_id": "r1"}}),
            ),
            Some(&events),
        )
        .unwrap();
        let parsed: Value =
            serde_json::from_str(detail["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["original"]["path"], Value::Null);
        assert!(parsed["ocr_text"].as_str().unwrap().contains("hello"));
    }

    #[test]
    fn lists_summaries_projects_and_memory() {
        let cfg = Config::default();
        let events = sample_events();
        let summaries = handle_line(
            &cfg,
            &test_data_dir(),
            &request(
                "tools/call",
                json!({"name": "list_summaries", "arguments": {"period": "hourly"}}),
            ),
            Some(&events),
        )
        .unwrap();
        let parsed: Value =
            serde_json::from_str(summaries["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(parsed["summaries"][0]["content"], "Built the daemon.");
        assert_eq!(parsed["summaries"][0]["curation"]["kept"], 1);

        let projects = handle_line(
            &cfg,
            &test_data_dir(),
            &request(
                "tools/call",
                json!({"name": "list_projects", "arguments": {}}),
            ),
            Some(&events),
        )
        .unwrap();
        let parsed: Value =
            serde_json::from_str(projects["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(parsed["projects"][0]["name"], "HyprRecal");
        assert_eq!(parsed["projects"][0]["accepted"], true);

        let memory = handle_line(
            &cfg,
            &test_data_dir(),
            &request(
                "tools/call",
                json!({"name": "memory_insights", "arguments": {}}),
            ),
            Some(&events),
        )
        .unwrap();
        let parsed: Value =
            serde_json::from_str(memory["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            parsed["insights"][0]["patterns"][0]["pattern"],
            "rabbit_hole"
        );
    }

    #[test]
    fn protocol_errors_and_notifications_are_handled() {
        let cfg = Config::default();
        let parse = handle_line(&cfg, &test_data_dir(), "{not json", Some(&[])).unwrap();
        assert_eq!(parse["error"]["code"], -32700);
        let too_big = handle_line(
            &cfg,
            &test_data_dir(),
            &"x".repeat(MAX_REQUEST_BYTES + 1),
            Some(&[]),
        )
        .unwrap();
        assert_eq!(too_big["error"]["code"], -32600);
        let notification = handle_line(
            &cfg,
            &test_data_dir(),
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
            Some(&[]),
        );
        assert!(notification.is_none());
        let unknown = handle_line(
            &cfg,
            &test_data_dir(),
            &json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}).to_string(),
            Some(&[]),
        )
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
        let unknown_tool = handle_line(
            &cfg,
            &test_data_dir(),
            &request("tools/call", json!({"name": "nope", "arguments": {}})),
            Some(&[]),
        )
        .unwrap();
        assert_eq!(unknown_tool["result"]["isError"], true);
    }

    #[test]
    fn ipc_snapshot_events_payload_is_parsed() {
        let body = json!({
            "pid": 1,
            "events": [{"event_type": "summary", "payload": {"content": "x"}}],
        })
        .to_string();
        let events = parse_events_from_ipc(&body).unwrap();
        assert_eq!(events.len(), 1);
        assert!(parse_events_from_ipc("not json").is_none());
    }
}
