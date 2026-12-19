//! HTTPS MCP client: JSON-RPC over the Streamable HTTP transport.
//!
//! The client is deliberately small and bounded: https only, one request at
//! a time, a configured timeout, no redirects to other hosts, and a hard cap
//! on the tools it exposes. Server URLs come from config; API keys come from
//! the environment variable each server names, never from config or logs.

use crate::daemon::config::{McpConfig, McpServer};
use crate::daemon::ports::SecretSource;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

const PROTOCOL_VERSION: &str = "2025-06-18";
/// Bound on tools exposed from all servers together.
const MAX_TOOLS: usize = 64;
/// Bound on one tool result handed back to the model.
pub const MAX_TOOL_RESULT_BYTES: usize = 32 * 1024;
/// Hard cap on a raw JSON-RPC response body before parsing.
const MAX_RESPONSE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTool {
    pub server: String,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

impl McpTool {
    /// The name the model sees: `mcp__<server>__<tool>`.
    pub fn qualified_name(&self) -> String {
        format!("mcp__{}__{}", self.server, self.name)
    }

    /// Split a qualified name back into (server, tool).
    pub fn parse_qualified(qualified: &str) -> Option<(String, String)> {
        let rest = qualified.strip_prefix("mcp__")?;
        let (server, tool) = rest.split_once("__")?;
        if server.is_empty() || tool.is_empty() {
            return None;
        }
        Some((server.to_string(), tool.to_string()))
    }

    /// Whether `allowed` (exact names, `mcp__server__*`, or `mcp__*`) lets it
    /// through. Bare `"mcp"` and `"*"` are not wildcards here; an empty list
    /// allows nothing.
    pub fn is_allowed_by(&self, allowed: &[String]) -> bool {
        let qualified = self.qualified_name();
        allowed.iter().any(|entry| {
            let entry = entry.trim();
            if entry == qualified {
                return true;
            }
            entry
                .strip_suffix('*')
                .is_some_and(|prefix| !prefix.is_empty() && qualified.starts_with(prefix))
        })
    }
}

pub struct McpClient {
    cfg: McpConfig,
    http: reqwest::Client,
    secrets: std::sync::Arc<dyn SecretSource>,
}

impl McpClient {
    pub fn new(cfg: &McpConfig, secrets: std::sync::Arc<dyn SecretSource>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(cfg.timeout_ms.max(1_000)))
            // A redirect could leave https for another host; refuse them.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("building MCP HTTP client")?;
        Ok(Self {
            cfg: cfg.clone(),
            http,
            secrets,
        })
    }

    pub fn enabled(&self) -> bool {
        self.cfg.enabled
    }

    /// Validate a server URL: https (when required), a host, no credentials
    /// embedded in the URL.
    pub fn validate_server(&self, server: &McpServer) -> Result<()> {
        validate_url(&server.url, self.cfg.allow_https_only, &server.name)
    }

    /// Tools of every enabled server, each one validated, capped and filtered
    /// by the caller's allow-list.
    pub async fn list_tools(&self, allowed: &[String]) -> Result<Vec<McpTool>> {
        if !self.cfg.enabled {
            return Ok(Vec::new());
        }
        let mut all = Vec::new();
        let mut failures = Vec::new();
        for server in self.cfg.servers.iter().filter(|s| s.enabled) {
            match self.list_server_tools(server).await {
                Ok(tools) => {
                    all.extend(tools.into_iter().filter(|tool| tool.is_allowed_by(allowed)))
                }
                Err(error) => failures.push(format!("{}: {error:#}", server.name)),
            }
            // Count only tools that will actually be exposed, so a noisy
            // server cannot crowd out allowed tools from later servers.
            if all.len() >= MAX_TOOLS {
                break;
            }
        }
        all.truncate(MAX_TOOLS);
        if all.is_empty() && !failures.is_empty() {
            bail!("no MCP tools available ({})", failures.join("; "));
        }
        Ok(all)
    }

    async fn list_server_tools(&self, server: &McpServer) -> Result<Vec<McpTool>> {
        self.validate_server(server)?;
        let session = self.initialize(server).await?;
        let result = self
            .rpc(server, &session, "tools/list", json!({}))
            .await
            .context("MCP tools/list")?;
        let tools = result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(tools
            .into_iter()
            .filter_map(|tool| {
                let name = tool.get("name").and_then(Value::as_str)?.to_string();
                Some(McpTool {
                    server: server.name.clone(),
                    name,
                    description: tool
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    input_schema: tool
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                })
            })
            .collect())
    }

    /// Call `mcp__server__tool` with JSON arguments and return the result as
    /// text, bounded by [`MAX_TOOL_RESULT_BYTES`]. The requested tool is
    /// re-checked against `allowed` here: the model can emit any name, so the
    /// advertised list alone is not an authorization gate.
    pub async fn call_tool(
        &self,
        qualified: &str,
        arguments: &str,
        allowed: &[String],
    ) -> Result<String> {
        if !self.cfg.enabled {
            bail!("MCP is disabled in config");
        }
        let (server_name, tool) =
            McpTool::parse_qualified(qualified).context("not an MCP tool name")?;
        let requested = McpTool {
            server: server_name.clone(),
            name: tool.clone(),
            description: String::new(),
            input_schema: Value::Null,
        };
        if !requested.is_allowed_by(allowed) {
            bail!("MCP tool '{qualified}' is not in chat.allowed_tools");
        }
        let server = self
            .cfg
            .servers
            .iter()
            .find(|s| s.name == server_name && s.enabled)
            .with_context(|| format!("MCP server '{server_name}' is not enabled"))?;
        self.validate_server(server)?;
        let args: Value = if arguments.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(arguments).context("tool arguments are not valid JSON")?
        };
        let session = self.initialize(server).await?;
        let result = self
            .rpc(
                server,
                &session,
                "tools/call",
                json!({ "name": tool, "arguments": args }),
            )
            .await
            .context("MCP tools/call")?;
        Ok(render_tool_result(&result))
    }

    /// `initialize` then `notifications/initialized`; keeps the session id
    /// the server may assign.
    async fn initialize(&self, server: &McpServer) -> Result<Session> {
        let id = next_id();
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "hyprrecal", "version": env!("CARGO_PKG_VERSION") },
            },
        });
        let (response, session_id) = self.post(server, &request, None).await?;
        let body = read_body_limited(response, MAX_RESPONSE_BYTES)
            .await
            .context("reading MCP initialize")?;
        let value = parse_rpc_body(&body)?;
        if let Some(error) = value.get("error") {
            bail!("MCP initialize failed: {error}");
        }
        let session = Session { id: session_id };
        // Best effort: servers that do not need it ignore it.
        let _ = self
            .post(
                server,
                &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                session.id.as_deref(),
            )
            .await;
        Ok(session)
    }

    async fn rpc(
        &self,
        server: &McpServer,
        session: &Session,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let request = json!({
            "jsonrpc": "2.0",
            "id": next_id(),
            "method": method,
            "params": params,
        });
        let (response, _) = self.post(server, &request, session.id.as_deref()).await?;
        let body = read_body_limited(response, MAX_RESPONSE_BYTES)
            .await
            .context("reading MCP response")?;
        let value = parse_rpc_body(&body)?;
        if let Some(error) = value.get("error") {
            bail!("MCP error: {error}");
        }
        Ok(value.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn post(
        &self,
        server: &McpServer,
        request: &Value,
        session: Option<&str>,
    ) -> Result<(reqwest::Response, Option<String>)> {
        let mut builder = self
            .http
            .post(&server.url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("MCP-Protocol-Version", PROTOCOL_VERSION)
            .json(request);
        if let Some(session) = session {
            builder = builder.header("MCP-Session-Id", session);
        }
        if !server.api_key_env.is_empty()
            && let Some(key) = self
                .secrets
                .get(&server.api_key_env)
                .filter(|k| !k.is_empty())
        {
            builder = builder.bearer_auth(key);
        }
        let response = builder
            .send()
            .await
            .with_context(|| format!("calling MCP server '{}'", server.name))?;
        let status = response.status();
        if !status.is_success() {
            bail!("MCP server '{}' returned {status}", server.name);
        }
        let session_id = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        Ok((response, session_id))
    }
}

#[derive(Debug)]
struct Session {
    id: Option<String>,
}

/// Read a JSON-RPC response body under a hard byte cap, including a
/// Content-Length pre-check, so a server cannot exhaust daemon memory.
async fn read_body_limited(mut response: reqwest::Response, limit: usize) -> Result<String> {
    if let Some(len) = response.content_length()
        && len > limit as u64
    {
        bail!("MCP response too large: {len} bytes");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .context("reading MCP response body")?
    {
        if bytes.len().saturating_add(chunk.len()) > limit {
            bail!("MCP response exceeds {limit} bytes");
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).context("MCP response was not valid UTF-8")
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn validate_url(raw: &str, https_only: bool, name: &str) -> Result<()> {
    let url = reqwest::Url::parse(raw).with_context(|| format!("MCP server '{name}' URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        bail!("MCP server '{name}' URL must not embed credentials");
    }
    if url.host_str().unwrap_or("").is_empty() {
        bail!("MCP server '{name}' URL has no host");
    }
    match url.scheme() {
        "https" => Ok(()),
        "http" if !https_only => Ok(()),
        "http" => bail!("MCP server '{name}' must use https"),
        other => bail!("MCP server '{name}' uses unsupported scheme '{other}'"),
    }
}

/// Parse a JSON-RPC response body: plain JSON, or an SSE stream whose
/// `data:` lines carry the message.
fn parse_rpc_body(body: &str) -> Result<Value> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        bail!("empty MCP response");
    }
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).context("invalid MCP JSON response");
    }
    for line in trimmed.lines() {
        let line = line.trim();
        if let Some(data) = line.strip_prefix("data:") {
            let data = data.trim();
            if data.starts_with('{') {
                return serde_json::from_str(data).context("invalid MCP SSE response");
            }
        }
    }
    bail!("MCP response was neither JSON nor an SSE data frame")
}

/// Model-facing text of a `tools/call` result: its content parts, bounded.
fn render_tool_result(result: &Value) -> String {
    let mut out = String::new();
    if let Some(parts) = result.get("content").and_then(Value::as_array) {
        for part in parts {
            match part.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        out.push_str(text);
                        out.push('\n');
                    }
                }
                other => {
                    out.push_str(&format!("[{} content]\n", other.unwrap_or("unknown")));
                }
            }
        }
    } else {
        out = result.to_string();
    }
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        out.insert_str(0, "tool reported an error: ");
    }
    let mut out = out.trim().to_string();
    if out.len() > MAX_TOOL_RESULT_BYTES {
        let mut end = MAX_TOOL_RESULT_BYTES;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push_str("\n[truncated]");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_secrets() -> std::sync::Arc<dyn SecretSource> {
        std::sync::Arc::new(crate::adapters::runtime::MapSecrets::default())
    }
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    /// A minimal Streamable-HTTP MCP server: answers initialize, tools/list
    /// and tools/call over plain HTTP on localhost. No TLS: the test config
    /// allows http explicitly.
    fn echo_tool() -> Value {
        json!({
            "name": "echo",
            "description": "Echo text",
            "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } } }
        })
    }

    async fn mock_mcp_server() -> String {
        mock_mcp_server_with_tools(vec![echo_tool()]).await
    }

    async fn mock_mcp_server_with_tools(tools: Vec<Value>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let tools = Value::Array(tools);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let tools = tools.clone();
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    // Headers first, then the body by Content-Length.
                    let header_end = loop {
                        let n = stream.read(&mut buf).await.unwrap();
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
                    let length: usize = head
                        .lines()
                        .find_map(|line| {
                            line.strip_prefix("content-length:")
                                .or_else(|| line.strip_prefix("Content-Length:"))
                        })
                        .and_then(|value| value.trim().parse().ok())
                        .unwrap_or(0);
                    while raw.len() < header_end + length {
                        let n = stream.read(&mut buf).await.unwrap();
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                    }
                    let body = String::from_utf8_lossy(&raw[header_end..]).to_string();
                    let request: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = request.get("id").cloned();
                    let response = match method {
                        "initialize" => json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": {
                                "protocolVersion": PROTOCOL_VERSION,
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "mock", "version": "1" }
                            }
                        }),
                        "tools/list" => json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": { "tools": tools }
                        }),
                        "tools/call" => {
                            let text = request["params"]["arguments"]["text"]
                                .as_str()
                                .unwrap_or("");
                            json!({
                                "jsonrpc": "2.0", "id": id,
                                "result": { "content": [{ "type": "text", "text": format!("echo: {text}") }] }
                            })
                        }
                        // notifications get no body
                        _ => Value::Null,
                    };
                    let body = if response.is_null() {
                        String::new()
                    } else {
                        response.to_string()
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}/mcp")
    }

    #[tokio::test]
    async fn lists_and_calls_tools_against_a_local_server() {
        let url = mock_mcp_server().await;
        let mut config = cfg(vec![server("mock", &url)]);
        config.allow_https_only = false;
        let client = McpClient::new(&config, test_secrets()).unwrap();

        let tools = client
            .list_tools(&["mcp__mock__*".into()])
            .await
            .expect("tools listed");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].qualified_name(), "mcp__mock__echo");
        assert_eq!(tools[0].description, "Echo text");

        let allowed = ["mcp__mock__*".to_string()];
        let result = client
            .call_tool("mcp__mock__echo", "{\"text\":\"hi\"}", &allowed)
            .await
            .expect("tool called");
        assert_eq!(result, "echo: hi");

        let error = client
            .call_tool("mcp__mock__echo", "{\"text\":\"hi\"}", &[])
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("chat.allowed_tools"), "{error}");
    }

    #[tokio::test]
    async fn allow_list_filters_before_the_tool_cap() {
        let blocked: Vec<Value> = (0..65)
            .map(|i| json!({ "name": format!("blocked{i}"), "inputSchema": { "type": "object" } }))
            .collect();
        let a = mock_mcp_server_with_tools(blocked).await;
        let b = mock_mcp_server_with_tools(vec![
            json!({ "name": "allowed", "inputSchema": { "type": "object" } }),
        ])
        .await;
        let mut config = cfg(vec![server("a", &a), server("b", &b)]);
        config.allow_https_only = false;
        let client = McpClient::new(&config, test_secrets()).unwrap();

        let tools = client
            .list_tools(&["mcp__b__allowed".into()])
            .await
            .expect("allowed tool from the second server");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].qualified_name(), "mcp__b__allowed");

        let all = client
            .list_tools(&["mcp__*".into()])
            .await
            .expect("wildcard tools");
        assert_eq!(all.len(), MAX_TOOLS);
    }

    #[tokio::test]
    async fn oversized_response_bodies_are_rejected_before_reading() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_RESPONSE_BYTES + 1
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        });
        let url = format!("http://{addr}/mcp");
        let mut config = cfg(vec![server("big", &url)]);
        config.allow_https_only = false;
        let client = McpClient::new(&config, test_secrets()).unwrap();
        let error = client.initialize(&server("big", &url)).await.unwrap_err();
        assert!(format!("{error:#}").contains("too large"), "{error:#}");
    }

    #[test]
    fn tool_results_truncate_on_utf8_boundaries() {
        let text = "€".repeat(MAX_TOOL_RESULT_BYTES);
        let result = json!({ "content": [{ "type": "text", "text": text }] });
        let rendered = render_tool_result(&result);
        assert!(rendered.len() <= MAX_TOOL_RESULT_BYTES + "\n[truncated]".len());
        assert!(rendered.ends_with("[truncated]"));
    }

    fn cfg(servers: Vec<McpServer>) -> McpConfig {
        McpConfig {
            enabled: true,
            allow_https_only: true,
            timeout_ms: 1000,
            servers,
        }
    }

    fn server(name: &str, url: &str) -> McpServer {
        McpServer {
            name: name.into(),
            url: url.into(),
            enabled: true,
            api_key_env: String::new(),
        }
    }

    #[test]
    fn urls_are_https_without_credentials() {
        let client = McpClient::new(&cfg(vec![]), test_secrets()).unwrap();
        assert!(
            client
                .validate_server(&server("a", "https://example.com/mcp"))
                .is_ok()
        );
        assert!(
            client
                .validate_server(&server("a", "http://example.com/mcp"))
                .is_err()
        );
        assert!(
            client
                .validate_server(&server("a", "https://user:pass@example.com/mcp"))
                .is_err()
        );
        assert!(
            client
                .validate_server(&server("a", "ftp://example.com"))
                .is_err()
        );
        assert!(client.validate_server(&server("a", "not a url")).is_err());
    }

    #[test]
    fn plain_http_is_allowed_only_when_configured() {
        let mut config = cfg(vec![]);
        config.allow_https_only = false;
        let client = McpClient::new(&config, test_secrets()).unwrap();
        assert!(
            client
                .validate_server(&server("a", "http://127.0.0.1:8080/mcp"))
                .is_ok()
        );
    }

    #[test]
    fn qualified_names_roundtrip() {
        let tool = McpTool {
            server: "docs".into(),
            name: "search".into(),
            description: String::new(),
            input_schema: json!({}),
        };
        assert_eq!(tool.qualified_name(), "mcp__docs__search");
        assert_eq!(
            McpTool::parse_qualified("mcp__docs__search"),
            Some(("docs".into(), "search".into()))
        );
        assert_eq!(McpTool::parse_qualified("read_note"), None);
    }

    #[test]
    fn allow_list_supports_exact_and_wildcards() {
        let tool = McpTool {
            server: "docs".into(),
            name: "search".into(),
            description: String::new(),
            input_schema: json!({}),
        };
        assert!(tool.is_allowed_by(&["mcp__docs__search".into()]));
        assert!(tool.is_allowed_by(&["mcp__docs__*".into()]));
        assert!(tool.is_allowed_by(&["mcp__*".into()]));
        assert!(!tool.is_allowed_by(&["mcp".into()]));
        assert!(!tool.is_allowed_by(&["*".into()]));
        assert!(!tool.is_allowed_by(&["mcp____*".into()]));
        assert!(!tool.is_allowed_by(&["mcp__other__*".into()]));
        assert!(!tool.is_allowed_by(&[]));
    }

    #[test]
    fn parses_json_and_sse_bodies() {
        let json = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#;
        assert_eq!(parse_rpc_body(json).unwrap()["result"]["tools"], json!([]));
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n";
        assert_eq!(parse_rpc_body(sse).unwrap()["result"], json!({}));
        assert!(parse_rpc_body("").is_err());
        assert!(parse_rpc_body("nonsense").is_err());
    }

    #[test]
    fn tool_results_are_text_bounded() {
        let result = json!({
            "content": [
                { "type": "text", "text": "hello" },
                { "type": "image", "data": "..." }
            ]
        });
        let out = render_tool_result(&result);
        assert!(out.contains("hello"));
        assert!(out.contains("[image content]"));

        let huge = json!({ "content": [{ "type": "text", "text": "x".repeat(MAX_TOOL_RESULT_BYTES + 10) }] });
        assert!(render_tool_result(&huge).ends_with("[truncated]"));
    }
}
