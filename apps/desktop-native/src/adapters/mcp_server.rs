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
    io::{self, BufRead, Write},
    path::Path,
    sync::Arc,
    time::Duration,
};

use crate::adapters::{provider_http, query};
use crate::daemon::copilot;
use crate::daemon::ports::{ModelMetadata, SecretSource};
use crate::daemon::{config::Config, records};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Bound on one incoming JSON-RPC line.
const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Bound on the daemon snapshot response.
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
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
    let request = format!(
        "GET /snapshot?limit={MAX_EVENTS} HTTP/1.1\r\nHost: hyprrecal\r\nConnection: close\r\n\r\n"
    );
    let reply = crate::adapters::ipc_client::request(
        cfg,
        data_dir,
        &request,
        MAX_SNAPSHOT_BYTES,
        Duration::from_secs(5),
    )
    .ok()?;
    if !(200..300).contains(&reply.status) {
        return None;
    }
    parse_events_from_ipc(&reply.body)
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
    let mut vector = copilot::vector_tool_spec();
    // Keep the historical MCP tool name for external clients.
    vector.name = "query_vector".into();
    copilot::capture_tool_specs()
        .into_iter()
        .chain(std::iter::once(vector))
        .map(|spec| {
            json!({
                "name": spec.name,
                "description": spec.description,
                "inputSchema": spec.parameters,
            })
        })
        .collect()
}

fn query_vector(
    metadata: &dyn ModelMetadata,
    secrets: &dyn SecretSource,
    data_dir: &std::path::Path,
    cfg: &Config,
    args: &Value,
) -> std::result::Result<Value, String> {
    let query = str_arg(args, "query").trim();
    if query.is_empty() {
        return Err("query is required".into());
    }
    let top_k = u64_arg(args, "top_k")
        .unwrap_or(cfg.chat.top_k as u64)
        .clamp(1, 32) as usize;
    provider_http::vector_query(cfg, metadata, secrets, data_dir, query, top_k)
        .map_err(|e| e.to_string())
}

fn call_tool(
    metadata: &dyn ModelMetadata,
    secrets: &dyn SecretSource,
    data_dir: &std::path::Path,
    cfg: &Config,
    events: &[Value],
    name: &str,
    args: &Value,
) -> std::result::Result<Value, String> {
    if let Some(result) = copilot::execute_capture_tool(name, args, events) {
        return result.map_err(|e| e.to_string());
    }
    match name {
        "query_vector" => query_vector(metadata, secrets, data_dir, cfg, args),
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
    pub metadata: std::sync::Arc<dyn ModelMetadata>,
}

impl ServerDeps {
    /// Compose from a config plus the resolved data directory; secrets come
    /// from the process environment (the CLI adapter).
    pub fn from_config(cfg: Config, data_dir: std::path::PathBuf) -> Self {
        let metadata = crate::adapters::metadata::FileModelMetadata::new(data_dir.clone());
        Self {
            cfg,
            data_dir,
            secrets: std::sync::Arc::new(crate::adapters::runtime::EnvSecrets),
            metadata: Arc::new(metadata),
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
        metadata,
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
                metadata.as_ref(),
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
        metadata: Arc::new(crate::adapters::metadata::FileModelMetadata::new(
            data_dir.to_path_buf(),
        )),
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
    deps.cfg.validate_with(deps.metadata.as_ref())?;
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
