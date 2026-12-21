//! Chat with the configured LLM, grounded in local daemon context.
//!
//! The request is a plain OpenAI-compatible chat completion built from the
//! same `llm` config the daemon uses. Context is the GUI's read-only snapshot
//! (recent events and focus), truncated to `chat.max_context_chars`, so
//! skipped-window content never reaches the model.
//!
//! Tools are explicit and bounded: local note tools, the capture-memory tools
//! shared with the MCP server, the vector-store query when it is configured,
//! and HTTPS MCP tools the user enabled. Every call is allow-listed by
//! `chat.allowed_tools`, executed locally, and its result is fed back to the
//! model as a `tool` message.

use crate::adapters::mcp::McpTool;
use crate::adapters::private_fs;
use crate::backend::notes;
use crate::daemon::config::Config;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};

use crate::daemon::copilot;
pub use crate::daemon::copilot::{
    ChatMessage, ChatReply, ToolCall, ToolSpec, local_tool_specs, truncate_chars,
};

/// How many model/tool rounds one user message may take.
pub const MAX_TOOL_ROUNDS: usize = 4;
/// Final assistant reply when the model keeps requesting tools past the limit.
pub const TOOL_LIMIT_REPLY: &str = "I reached the tool-call limit before answering.";
const MAX_HISTORY: usize = 200;

/// One saved conversation. Sessions are listed separately from the active
/// transcript; the model context still takes at most `MAX_HISTORY` messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSession {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
}

impl ChatSession {
    pub fn new(id: String, now: String) -> Self {
        Self {
            id,
            title: "New chat".into(),
            updated_at: now,
            archived: false,
            messages: Vec::new(),
        }
    }
}

pub fn new_session_id() -> String {
    let stamp = chrono::Utc::now()
        .timestamp_nanos_opt()
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis() * 1_000_000);
    format!("session_{stamp}")
}

/// A short session title from the first user turn.
pub fn title_for_messages(messages: &[ChatMessage]) -> String {
    let first = messages
        .iter()
        .find(|message| message.role == "user" && !message.content.trim().is_empty())
        .map(|message| {
            message
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        });
    match first {
        Some(text) if !text.is_empty() => {
            let mut title: String = text.chars().take(60).collect();
            if text.chars().count() > 60 {
                title.push('…');
            }
            title
        }
        _ => "New chat".into(),
    }
}

fn history_path() -> PathBuf {
    crate::adapters::runtime::paths_from_env()
        .data_dir
        .join("chat_history.json")
}

fn sessions_path() -> PathBuf {
    crate::adapters::runtime::paths_from_env()
        .data_dir
        .join("chat_sessions.json")
}

/// Serializes every read-modify-write of `chat_sessions.json` and
/// `chat_history.json` in this process.
static SESSIONS_LOCK: Mutex<()> = Mutex::new(());

fn lock_sessions() -> MutexGuard<'static, ()> {
    SESSIONS_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn read_sessions_unlocked() -> Result<Option<Vec<ChatSession>>> {
    let path = sessions_path();
    match fs::read_to_string(&path) {
        Ok(raw) => {
            let sessions: Vec<ChatSession> = serde_json::from_str(&raw)
                .with_context(|| format!("invalid chat_sessions.json at {}", path.display()))?;
            Ok(Some(sessions))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn legacy_history_session_unlocked() -> Result<Option<ChatSession>> {
    let path = history_path();
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let history: VecDeque<ChatMessage> = serde_json::from_str(&raw)
        .with_context(|| format!("invalid chat_history.json at {}", path.display()))?;
    let history: Vec<ChatMessage> = history.into_iter().collect();
    if history.is_empty() {
        return Ok(None);
    }
    Ok(Some(ChatSession {
        id: new_session_id(),
        title: title_for_messages(&history),
        updated_at: chrono::Utc::now().to_rfc3339(),
        archived: false,
        messages: history,
    }))
}

fn write_sessions_unlocked(sessions: &[ChatSession]) -> Result<()> {
    // Refuse to replace an existing store that cannot be read or parsed. The
    // file is the only copy of the saved conversations until recovery.
    let _ = read_sessions_unlocked()?;
    let path = sessions_path();
    let serialized = serde_json::to_vec_pretty(sessions)?;
    private_fs::write_atomic(&path, &serialized)
}

fn write_history_unlocked(history: &[ChatMessage]) -> Result<()> {
    let path = history_path();
    let start = history.len().saturating_sub(MAX_HISTORY);
    let bounded: VecDeque<&ChatMessage> = history[start..].iter().collect();
    let serialized = serde_json::to_vec_pretty(&bounded)?;
    private_fs::write_atomic(&path, &serialized)
}

/// Load saved conversations. Older installs only have `chat_history.json`:
/// migrate that transcript into one session on first read, but only when
/// `chat_sessions.json` is genuinely absent. A corrupt store is reported and
/// left untouched.
pub fn load_sessions() -> Result<Vec<ChatSession>> {
    let _guard = lock_sessions();
    if let Some(sessions) = read_sessions_unlocked()? {
        return Ok(sessions);
    }
    let Some(session) = legacy_history_session_unlocked()? else {
        return Ok(Vec::new());
    };
    let sessions = vec![session];
    write_sessions_unlocked(&sessions)?;
    Ok(sessions)
}

/// Persist the session list and optional legacy active transcript under one
/// lock. An existing corrupt store is never overwritten.
pub fn persist_sessions(sessions: &[ChatSession], history: Option<&[ChatMessage]>) -> Result<()> {
    let _guard = lock_sessions();
    write_sessions_unlocked(sessions)?;
    if let Some(history) = history {
        write_history_unlocked(history)?;
    }
    Ok(())
}

fn config() -> Result<Config> {
    let paths = crate::adapters::runtime::paths_from_env();
    let metadata = crate::adapters::metadata::FileModelMetadata::new(paths.data_dir);
    crate::adapters::config_store::load_or_default(&paths.config_path, &metadata)
}

/// A short, local context block for the system prompt.
pub fn context_from_snapshot(snapshot: Option<&crate::backend::snapshot::UiSnapshot>) -> String {
    let Some(snapshot) = snapshot else {
        return "No local context available.".into();
    };
    let mut out = String::from("Local HyprRecal context (read-only):\n");
    if let Some(focus) = snapshot.dashboard.get("currentFocus") {
        out.push_str(&format!("Current focus: {}\n", focus));
    }
    out.push_str("Recent events (newest last):\n");
    for event in snapshot.events.iter().rev().take(60).rev() {
        let kind = event
            .get("event_type")
            .and_then(Value::as_str)
            .unwrap_or("event");
        let at = event.get("timestamp").and_then(Value::as_str).unwrap_or("");
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        let mut payload = payload.to_string();
        truncate_chars(&mut payload, 300);
        out.push_str(&format!("- {at} {kind} {payload}\n"));
    }
    out
}

impl ToolSpec {
    pub fn from_mcp(tool: &McpTool) -> Self {
        Self {
            name: tool.qualified_name(),
            description: tool.description.clone(),
            parameters: tool.input_schema.clone(),
        }
    }
}

/// Send the conversation plus local context and the available tools.
pub fn send(history: &[ChatMessage], context: &str, tools: &[ToolSpec]) -> Result<ChatReply> {
    let cfg = config()?;
    if !cfg.chat.enabled {
        bail!("chat is disabled in config");
    }
    let paths = crate::adapters::runtime::paths_from_env();
    let metadata = crate::adapters::metadata::FileModelMetadata::new(paths.data_dir);
    if !crate::daemon::providers::llm_configured(&cfg.llm, &metadata) {
        bail!("no LLM provider configured (set llm.provider or llm.endpoint in config.json)");
    }
    let secrets: &dyn crate::daemon::ports::SecretSource = &crate::adapters::runtime::EnvSecrets;
    crate::adapters::provider_http::complete_chat(&cfg, &metadata, secrets, history, context, tools)
}

/// Execute an allow-listed local tool. MCP tools are executed by the MCP
/// client, which re-checks the same `chat.allowed_tools` list.
pub fn execute_local_tool(
    name: &str,
    arguments: &str,
    allowed: &[String],
    events: &[Value],
) -> Result<String> {
    if !crate::daemon::config::tool_allowed(name, allowed) {
        bail!("tool '{name}' is not in chat.allowed_tools");
    }
    let args: Value = if arguments.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(arguments).context("tool arguments are not valid JSON")?
    };
    if let Some(result) = copilot::execute_capture_tool(name, &args, events) {
        return Ok(result?.to_string());
    }
    match name {
        "read_note" => read_note(&args),
        "update_note" => update_note(&args),
        "vector_query" => vector_query(&args),
        "web_search" => web_search(&args),
        other => bail!("unknown local tool '{other}'"),
    }
}

fn web_search(args: &Value) -> Result<String> {
    let cfg = config()?;
    if !cfg.web_search.enabled {
        bail!("web search is disabled in config");
    }
    let query = args.get("query").and_then(Value::as_str).unwrap_or("");
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let secrets: &dyn crate::daemon::ports::SecretSource = &crate::adapters::runtime::EnvSecrets;
    let results = crate::adapters::web_search::search(secrets, &cfg, query, limit)?;
    Ok(crate::adapters::web_search::results_json(&results).to_string())
}

fn read_note(args: &Value) -> Result<String> {
    let id = args.get("id").and_then(Value::as_str).unwrap_or("");
    let title = args
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let notes = notes::load_notes()?;
    let found = notes.iter().find(|note| {
        !note.archived
            && ((!id.is_empty() && note.id == id)
                || (!title.is_empty() && note.title.to_lowercase().contains(&title)))
    });
    match found {
        Some(note) => Ok(serde_json::to_string(note)?),
        None => Ok("No matching note.".into()),
    }
}

fn update_note(args: &Value) -> Result<String> {
    let id = args.get("id").and_then(Value::as_str).unwrap_or("");
    if id.is_empty() {
        bail!("update_note needs the note id");
    }
    // Optimistic concurrency needs the version the model actually read; an
    // update without it could silently overwrite a concurrent edit.
    let version = args
        .get("version")
        .and_then(Value::as_u64)
        .context("update_note needs the note version it is editing")?;
    let title = args.get("title").and_then(Value::as_str);
    let content = args.get("content").and_then(Value::as_str);
    let saved = notes::update_note_for_chat(id, version, title, content)?;
    Ok(serde_json::to_string(&saved)?)
}

fn vector_query(args: &Value) -> Result<String> {
    let cfg = config()?;
    if !(cfg.embeddings.enabled && cfg.vector_store.enabled) {
        bail!("vector search is not configured");
    }
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .context("vector_query needs a query")?;
    let top_k = args
        .get("top_k")
        .and_then(Value::as_u64)
        .unwrap_or(cfg.chat.top_k as u64)
        .clamp(1, 32) as usize;
    let paths = crate::adapters::runtime::paths_from_env();
    let metadata = crate::adapters::metadata::FileModelMetadata::new(paths.data_dir.clone());
    let secrets: &dyn crate::daemon::ports::SecretSource = &crate::adapters::runtime::EnvSecrets;
    let result = crate::adapters::provider_http::vector_query(
        &cfg,
        &metadata,
        secrets,
        &paths.data_dir,
        query,
        top_k,
    )?;
    Ok(result.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_tools_follow_configuration() {
        let cfg = Config::default();
        let names: Vec<String> = local_tool_specs(&cfg)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert_eq!(names.len(), 7);
        assert!(names.contains(&"read_note".to_string()));
        assert!(names.contains(&"update_note".to_string()));
        assert!(names.contains(&"search_captures".to_string()));
        assert!(!names.contains(&"web_search".to_string()));

        let mut cfg = Config::default();
        cfg.web_search.enabled = true;
        let names: Vec<String> = local_tool_specs(&cfg)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert!(names.contains(&"web_search".to_string()));
        assert!(!local_tool_specs(&cfg).is_empty());

        let mut cfg = Config::default();
        cfg.embeddings.enabled = true;
        cfg.vector_store.enabled = true;
        cfg.vector_store.endpoint = "https://vector.example".into();
        let names: Vec<String> = local_tool_specs(&cfg)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert!(names.contains(&"vector_query".to_string()));

        cfg.web_search.enabled = false;
        cfg.chat.allowed_tools = vec!["read_note".into()];
        let names: Vec<String> = local_tool_specs(&cfg)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert_eq!(names, vec!["read_note"]);
        let error = execute_local_tool("update_note", "{}", &cfg.chat.allowed_tools, &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("chat.allowed_tools"), "{error}");

        cfg.chat.allowed_tools = vec!["*".into()];
        assert!(local_tool_specs(&cfg).is_empty());
        cfg.chat.allowed_tools = vec![" * ".into()];
        assert!(!crate::daemon::config::tool_allowed(
            "read_note",
            &cfg.chat.allowed_tools
        ));
        cfg.chat.allowed_tools = vec!["read_*".into()];
        let names: Vec<String> = local_tool_specs(&cfg)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert_eq!(names, vec!["read_note"]);
    }

    #[test]
    fn truncation_respects_utf8_boundaries() {
        let mut text = "€".repeat(200);
        truncate_chars(&mut text, 5);
        assert_eq!(text.chars().count(), 5);
        let mut short = "ok".to_string();
        truncate_chars(&mut short, 5);
        assert_eq!(short, "ok");
    }

    #[test]
    fn mcp_tools_convert_to_specs() {
        let tool = McpTool {
            server: "docs".into(),
            name: "search".into(),
            description: "Search docs".into(),
            input_schema: json!({ "type": "object" }),
        };
        let spec = ToolSpec::from_mcp(&tool);
        assert_eq!(spec.name, "mcp__docs__search");
        assert_eq!(spec.to_json()["function"]["parameters"]["type"], "object");
    }

    #[test]
    fn update_note_requires_the_version_it_is_based_on() {
        let err = update_note(&json!({ "id": "n1", "content": "new" }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("version"), "{err}");
        let tools = local_tool_specs(&Config::default());
        let update = tools.iter().find(|t| t.name == "update_note").unwrap();
        assert_eq!(
            update.to_json()["function"]["parameters"]["required"],
            json!(["id", "version"])
        );
    }

    #[test]
    fn capture_tools_read_snapshot_events_and_hide_deleted_paths() {
        use crate::daemon::diff::{DiffAlgorithm, DiffStats};
        use crate::daemon::focus::{FocusInfo, WindowContext};
        use crate::daemon::records::{CaptureManifest, OriginalImage};
        let manifest = serde_json::to_value(CaptureManifest {
            schema_version: 1,
            run_id: "r1".into(),
            captured_at: "2026-01-02T10:00:00Z".into(),
            trigger: "smart".into(),
            focus: FocusInfo {
                timestamp: "2026-01-02T10:00:00Z".into(),
                class: "dev.zed.Zed".into(),
                title: "main.rs".into(),
                workspace_id: 1,
                ..Default::default()
            },
            window: WindowContext {
                process: Some("zed".into()),
                ..Default::default()
            },
            original: OriginalImage {
                width: 10,
                height: 10,
                sha256: "sha".into(),
                bytes: 1,
                stored: true,
                path: Some("/data/frames/r1.png".into()),
                retention_mode: "curated".into(),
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
                regions: vec![],
                computed_at: "2026-01-02T10:00:00Z".into(),
            },
        })
        .unwrap();
        let events = vec![
            json!({
                "timestamp": "2026-01-02T10:00:00Z",
                "event_type": "capture_manifest",
                "payload": manifest,
            }),
            json!({
                "timestamp": "2026-01-02T10:00:01Z",
                "event_type": "ocr_result",
                "payload": {"run_id": "r1", "text": "fn main hello"}
            }),
        ];
        let allowed = vec!["search_captures".to_string(), "get_capture".to_string()];
        let found =
            execute_local_tool("search_captures", r#"{"query":"hello"}"#, &allowed, &events)
                .unwrap();
        let parsed: Value = serde_json::from_str(&found).unwrap();
        assert_eq!(parsed["captures"][0]["run_id"], "r1");
        assert_eq!(
            parsed["captures"][0]["original_path"],
            "/data/frames/r1.png"
        );

        let detail =
            execute_local_tool("get_capture", r#"{"run_id":"r1"}"#, &allowed, &events).unwrap();
        let parsed: Value = serde_json::from_str(&detail).unwrap();
        assert_eq!(parsed["ocr_text"], "fn main hello");
        assert!(
            execute_local_tool("get_capture", r#"{"run_id":"missing"}"#, &allowed, &events)
                .is_err()
        );
        assert!(execute_local_tool("get_capture", r#"{}"#, &allowed, &events).is_err());
    }

    #[test]
    fn unknown_local_tool_is_an_error() {
        let allowed = ["nope".to_string()];
        let err = execute_local_tool("nope", "{}", &allowed, &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown local tool"));
        assert!(
            execute_local_tool("read_note", "not json", &["read_note".to_string()], &[]).is_err()
        );
    }

    fn with_chat_data_dir<T>(name: &str, f: impl FnOnce(&PathBuf) -> T) -> T {
        let _guard = crate::backend::test_env::lock();
        let dir =
            std::env::temp_dir().join(format!("hyprrecal-chat-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let previous = std::env::var_os("HYPRRECAL_DATA_DIR");
        // SAFETY: test_env::lock serializes env mutation within this test binary.
        unsafe { std::env::set_var("HYPRRECAL_DATA_DIR", &dir) };
        let result = f(&dir);
        match previous {
            Some(value) => {
                // SAFETY: test_env::lock is still held.
                unsafe { std::env::set_var("HYPRRECAL_DATA_DIR", value) };
            }
            None => {
                // SAFETY: test_env::lock is still held.
                unsafe { std::env::remove_var("HYPRRECAL_DATA_DIR") };
            }
        }
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn corrupt_session_store_is_reported_and_not_overwritten() {
        with_chat_data_dir("corrupt", |dir| {
            fs::write(
                dir.join("chat_history.json"),
                serde_json::to_string(&vec![ChatMessage::user("legacy")]).unwrap(),
            )
            .unwrap();
            fs::write(dir.join("chat_sessions.json"), "{not valid json").unwrap();

            let error = load_sessions().unwrap_err().to_string();
            assert!(error.contains("invalid chat_sessions.json"), "{error}");
            assert_eq!(
                fs::read_to_string(dir.join("chat_sessions.json")).unwrap(),
                "{not valid json"
            );

            let error = persist_sessions(&[], None).unwrap_err().to_string();
            assert!(error.contains("invalid chat_sessions.json"), "{error}");
            assert_eq!(
                fs::read_to_string(dir.join("chat_sessions.json")).unwrap(),
                "{not valid json"
            );
        });
    }

    #[test]
    fn legacy_history_migrates_only_when_sessions_file_is_absent() {
        with_chat_data_dir("migrate", |dir| {
            fs::write(
                dir.join("chat_history.json"),
                serde_json::to_string(&vec![ChatMessage::user("old question")]).unwrap(),
            )
            .unwrap();
            let sessions = load_sessions().unwrap();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].messages[0].content, "old question");
            let stored: Vec<ChatSession> =
                serde_json::from_str(&fs::read_to_string(dir.join("chat_sessions.json")).unwrap())
                    .unwrap();
            assert_eq!(stored[0].id, sessions[0].id);
        });
    }

    #[test]
    fn persist_writes_sessions_and_legacy_history_together() {
        with_chat_data_dir("persist", |dir| {
            let sessions = vec![ChatSession {
                id: "s1".into(),
                title: "Latest".into(),
                updated_at: "2026-01-01T00:00:00Z".into(),
                archived: false,
                messages: vec![ChatMessage::assistant("answer")],
            }];
            let history = vec![ChatMessage::user("question")];
            persist_sessions(&sessions, Some(&history)).unwrap();
            let stored: Vec<ChatSession> =
                serde_json::from_str(&fs::read_to_string(dir.join("chat_sessions.json")).unwrap())
                    .unwrap();
            assert_eq!(stored[0].title, "Latest");
            let saved_history: Vec<ChatMessage> =
                serde_json::from_str(&fs::read_to_string(dir.join("chat_history.json")).unwrap())
                    .unwrap();
            assert_eq!(saved_history[0].content, "question");
        });
    }
}
