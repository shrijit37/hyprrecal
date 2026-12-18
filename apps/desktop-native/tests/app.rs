//! Headless UI tests: the real root component, mounted with the engine.
//!
//! Each test gets an isolated config/data directory so it never reads or
//! writes the user's profile, and never starts the embedded daemon. The
//! environment is process-global, so a lock keeps tests from racing.

#![cfg(feature = "gui")]

use hyprrecal_desktop_native::App;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn isolate(name: &str) -> (MutexGuard<'static, ()>, PathBuf) {
    let guard = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    let dir =
        std::env::temp_dir().join(format!("hyprrecal-nsh-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: the lock is held for the whole test, so no other test reads or
    // writes the environment while the app resolves its paths.
    unsafe {
        std::env::set_var("HYPRRECAL_CONFIG", dir.join("config.json"));
        std::env::set_var("HYPRRECAL_DATA_DIR", dir.join("data"));
        std::env::set_var("HYPRRECAL_NO_EMBEDDED_DAEMON", "1");
    }
    (guard, dir)
}

fn start(name: &str) -> (Headless, MutexGuard<'static, ()>) {
    let (guard, _dir) = isolate(name);
    let app =
        Headless::start(EngineConfig::new(Root::of::<App>())).expect("the app mounts headless");
    (app, guard)
}

#[test]
fn every_page_renders_and_navigates() {
    let (mut app, _guard) = start("pages");
    app.wait_for("HyprRecal").unwrap();
    app.wait_for("Dashboard").unwrap();

    app.press("Timeline").unwrap();
    app.wait_for("Capture runs").unwrap();

    app.press("Projects").unwrap();
    app.wait_for("Inferred projects").unwrap();

    app.press("Summaries").unwrap();
    app.wait_for("Summary events").unwrap();

    app.press("Chat").unwrap();
    app.wait_for("Conversation").unwrap();

    app.press("Notes").unwrap();
    app.wait_for("Editor").unwrap();
    app.wait_for("New note").unwrap();

    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    app.wait_for("Retention mode").unwrap();
    app.wait_for("Save config").unwrap();

    app.press("Privacy / Data").unwrap();
    app.wait_for("Skip audit (recent events)").unwrap();
    app.wait_for("Privacy settings").unwrap();
    assert_no_raw_dumps(&app);
}

fn screen_blob(app: &Headless) -> String {
    app.screen()
        .texts()
        .into_iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_no_raw_dumps(app: &Headless) {
    let blob = screen_blob(app);
    assert!(
        !blob.contains("{\""),
        "screen must not render raw JSON objects:\n{blob}"
    );
    for marker in [
        "\"event_type\"",
        "\"payload\"",
        "\"changed_pixels\"",
        "\"retention_mode\"",
        "\"skip_title_patterns\"",
        "\"project_tracking\"",
        "\"tool_calls\"",
    ] {
        assert!(
            !blob.contains(marker),
            "screen must not dump raw key {marker}:\n{blob}"
        );
    }
}

/// The LevelDB `close` response is sent just before the writer thread drops
/// its handle, so wait until the lock is actually released before the app
/// snapshot opens the same log in-process.
fn wait_until_log_readable(path: &std::path::Path) {
    for _ in 0..200 {
        if hyprrecal_desktop_native::daemon::query::query_logs_tail(path, None, 10).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("leveldb log at {} never became readable", path.display());
}

#[test]
fn notes_roundtrip_through_the_local_store() {
    let (mut app, _guard) = start("notes");
    app.wait_for("HyprRecal").unwrap();
    app.press("Notes").unwrap();
    app.wait_for("New note").unwrap();
    app.press("New note").unwrap();
    // The draft is empty; saving creates a note named "Untitled note".
    app.press("Save note").unwrap();
    app.wait_for("Note saved.").unwrap();
    app.wait_for("Untitled note").unwrap();
}

/// Seed a real LevelDB log plus a crop and a description, then open the
/// timeline and its screenshot viewer. This exercises the same read path
/// the daemon serves, without a daemon.
#[test]
fn timeline_shows_a_capture_run_and_its_crops() {
    let (_guard, dir) = isolate("timeline");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::daemon::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append_now(
                "capture_run",
                &serde_json::json!({
                    "run_id": "run-test-1",
                    "status": "changed",
                    "diff": { "changed_pixels": 12, "regions": 1 },
                }),
            )
            .await
            .unwrap();
        store
            .append_now("daemon_start", &serde_json::json!({ "pid": 1 }))
            .await
            .unwrap();
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));

    let crop_dir = data.join("crops").join("run-test-1");
    std::fs::create_dir_all(&crop_dir).unwrap();
    // A valid 1×1 transparent PNG.
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    std::fs::write(crop_dir.join("0001.png"), PNG_1X1).unwrap();
    std::fs::write(
        data.join("capture_descriptions.json"),
        serde_json::json!({
            "run-test-1": {
                "runId": "run-test-1",
                "description": "Edited an editor buffer.",
                "source": "user",
                "updatedAt": "2026-01-01T00:00:00Z"
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Timeline").unwrap();
    app.wait_for("Capture runs").unwrap();
    app.wait_for("Open").unwrap();
    app.press("Open").unwrap();
    app.wait_for("#1").unwrap();
    app.wait_for("1×1").unwrap();
    app.wait_for("0 KB").unwrap();
    app.wait_for("Saved description").unwrap();
    app.wait_for("User").unwrap();
    app.wait_for("Edited an editor buffer.").unwrap();
    app.wait_for("Changed regions").unwrap();
    assert_no_raw_dumps(&app);
}

/// A minimal OpenAI-compatible chat server: the first request answers with a
/// `read_note` tool call, every later one with a final text. Request bodies
/// are recorded so the test can assert the tool result was fed back.
fn mock_llm_server() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break 0;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            if header_end == 0 {
                continue;
            }
            let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
            let length: usize = head
                .lines()
                .find_map(|line| {
                    let lower = line.to_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().to_string())
                })
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            while raw.len() < header_end + length {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let body = String::from_utf8_lossy(&raw[header_end..]).to_string();
            let count = {
                let mut log = log.lock().unwrap();
                log.push(body);
                log.len()
            };
            let message = if count == 1 {
                serde_json::json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [{
                                "id": "call_1",
                                "type": "function",
                                "function": { "name": "read_note", "arguments": "{\"title\":\"Roadmap\"}" }
                            }]
                        }
                    }]
                })
            } else {
                serde_json::json!({
                    "choices": [{ "message": { "role": "assistant", "content": "I found your note." } }]
                })
            };
            let body = message.to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (format!("http://{addr}/v1/chat/completions"), requests)
}

/// A minimal chat endpoint that always answers HTTP 500.
fn mock_failing_llm_server() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = 0usize;
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            if header_end == 0 {
                continue;
            }
            let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
            let length: usize = head
                .lines()
                .find_map(|line| {
                    let lower = line.to_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().to_string())
                })
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            while raw.len() < header_end + length {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let body = "upstream unavailable";
            let reply = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    format!("http://{addr}/v1/chat/completions")
}

/// The whole tool loop without credentials: mock LLM returns a tool call,
/// the app runs `read_note` locally, feeds the result back, gets a final
/// answer and persists the transcript.
#[test]
fn chat_runs_a_tool_call_and_persists_the_transcript() {
    let (_guard, dir) = isolate("chat-tools");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("notes.json"),
        serde_json::json!([{
            "id": "note_1",
            "title": "Roadmap",
            "content": "Ship v1",
            "projectId": null,
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "version": 1,
            "source": "test"
        }])
        .to_string(),
    )
    .unwrap();

    let (endpoint, requests) = mock_llm_server();
    let mut config = hyprrecal_desktop_native::daemon::config::Config::default();
    config.llm.endpoint = endpoint;
    config.llm.api_key_env = String::new();
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Chat").unwrap();
    app.wait_for("Conversation").unwrap();
    app.type_text(
        "text:Ask about your screen memory",
        "what was I working on?",
    )
    .unwrap();
    app.press("Send").unwrap();

    if app.wait_for("I found your note.").is_err() {
        let texts = app.screen().texts();
        panic!(
            "no final answer; requests={:?}; screen={:?}",
            requests.lock().unwrap(),
            texts
        );
    }
    app.wait_for("Assistant · tool calls").unwrap();
    app.wait_for("Tool call").unwrap();
    app.wait_for("Tool result").unwrap();
    app.wait_for("Ship v1").unwrap();
    let blob = screen_blob(&app);
    assert!(
        blob.contains("Roadmap"),
        "tool arguments render as structured rows"
    );
    assert!(
        !blob.contains("{\"title\"") && !blob.contains("{\"id\""),
        "tool calls and results must not dump raw JSON:\n{blob}"
    );

    let requests = requests.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        2,
        "one round for the tool call, one for the answer"
    );
    assert!(
        requests[0].contains("\"role\":\"user\""),
        "first request has the user turn"
    );
    assert!(
        requests[1].contains("\"role\":\"tool\""),
        "second request carries the tool result back to the model"
    );
    assert!(
        requests[1].contains("Ship v1"),
        "the tool result is the note body"
    );

    // The transcript is persisted after the loop ends.
    let history = data.join("chat_history.json");
    for _ in 0..50 {
        if history.exists() {
            let saved = std::fs::read_to_string(&history).unwrap();
            if saved.contains("I found your note.") {
                assert!(saved.contains("read_note"));
                assert!(saved.contains("Ship v1"));
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("chat transcript was not persisted");
}

/// Seed real events in the shapes the daemon writes and check that the
/// projects, summaries and privacy pages project them into structured
/// components (badges, meters, tables) rather than raw JSON or text dumps.
#[test]
fn structured_pages_project_events_into_components() {
    let (_guard, dir) = isolate("structured");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::daemon::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append_now(
                "project_inference",
                &serde_json::json!({
                    "timestamp": "2026-01-01T00:00:00Z",
                    "response": {
                        "name": "HyprRecal",
                        "confidence": 0.91,
                        "reason": "Editing the native timeline UI"
                    },
                    "confidence": 0.91,
                    "threshold": 0.72,
                    "accepted": true
                }),
            )
            .await
            .unwrap();
        store
            .append_now(
                "project_inference",
                &serde_json::json!({
                    "timestamp": "2026-01-01T01:00:00Z",
                    "response": {
                        "name": "Side Quest",
                        "confidence": 0.31,
                        "reason": "Brief window switch"
                    },
                    "confidence": 0.31,
                    "threshold": 0.72,
                    "accepted": false
                }),
            )
            .await
            .unwrap();
        store
            .append_now(
                "summary",
                &serde_json::json!({
                    "period": "hourly",
                    "starts_at": "2026-01-01T00:00:00Z",
                    "ends_at": "2026-01-01T01:00:00Z",
                    "content": { "summary": "Worked on the native timeline UI for an hour." },
                    "model": "gpt-4o-mini",
                    "token_usage": { "total_tokens": 321 }
                }),
            )
            .await
            .unwrap();
        store
            .append_now(
                "capture_skipped",
                &serde_json::json!({
                    "run_id": "run-skip-1",
                    "skips": [{ "skipped": true, "reason": "private browsing window" }]
                }),
            )
            .await
            .unwrap();
        store
            .append_now(
                "capture_skipped",
                &serde_json::json!({
                    "run_id": "run-skip-2",
                    "skips": [{ "skipped": true, "reason": "password manager" }]
                }),
            )
            .await
            .unwrap();
        store
            .append_now(
                "capture_skipped",
                &serde_json::json!({
                    "run_id": "run-skip-3",
                    "skips": [{ "skipped": true, "reason": "private browsing window" }]
                }),
            )
            .await
            .unwrap();
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();

    app.press("Projects").unwrap();
    app.wait_for("Inferred projects").unwrap();
    app.wait_for("Editing the native timeline UI").unwrap();
    app.wait_for("Accepted · threshold 72%").unwrap();
    app.wait_for("Below threshold · 72%").unwrap();
    app.wait_for("Project tracking settings").unwrap();
    assert_no_raw_dumps(&app);

    app.press("Summaries").unwrap();
    app.wait_for("Summary events").unwrap();
    app.wait_for("Worked on the native timeline UI for an hour.")
        .unwrap();
    app.wait_for("Model gpt-4o-mini").unwrap();
    app.wait_for("321 tokens").unwrap();
    app.wait_for("Summary settings").unwrap();
    assert_no_raw_dumps(&app);

    app.press("Privacy / Data").unwrap();
    app.wait_for("Skip audit (recent events)").unwrap();
    app.wait_for("Skipped observations").unwrap();
    app.wait_for("private browsing window").unwrap();
    app.wait_for("password manager").unwrap();
    app.wait_for("Share").unwrap();
    assert_no_raw_dumps(&app);
    let blob = screen_blob(&app);
    assert!(
        blob.contains("2") && blob.contains("67%"),
        "skip audit groups reasons with counts and share: {blob}"
    );
}

#[test]
fn number_inputs_keep_intermediate_text_while_editing() {
    let (mut app, _guard) = start("number-draft");
    app.wait_for("HyprRecal").unwrap();
    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    let field = "label:Capture interval (s)";
    app.wait_for(field).unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("90"));

    // Clearing shows an empty controlled input instead of snapping back to
    // the draft's old value.
    app.clear(field).unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));

    // A lone minus sign is not a number yet, but must stay visible so a
    // multi-step negative value can be typed.
    app.type_text(field, "-").unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("-"));
    app.type_text(field, "1").unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("-1"));

    // Clear again and replace with a positive interval.
    app.clear(field).unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    app.type_text(field, "120").unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some("120"));
}

#[test]
fn saving_settings_reports_reload_failure_after_writing_config() {
    let (mut app, _guard) = start("save-reload");
    app.wait_for("HyprRecal").unwrap();
    app.press("Settings").unwrap();
    app.wait_for("Capture settings").unwrap();
    app.wait_for("label:Capture interval (s)").unwrap();
    app.press("Save config").unwrap();
    app.wait_for(r"text:/Settings saved to config\.json, but daemon reload failed/")
        .unwrap();
    let path = hyprrecal_desktop_native::daemon::config::Config::default_path();
    assert!(
        path.exists(),
        "config.json is committed even when daemon reload fails"
    );
    let loaded = hyprrecal_desktop_native::daemon::config::Config::load(&path).unwrap();
    assert_eq!(loaded.capture.interval_secs, 90);
}

#[test]
fn failed_chat_send_rolls_back_dangling_user_turn() {
    let (_guard, dir) = isolate("chat-failure");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut config = hyprrecal_desktop_native::daemon::config::Config::default();
    config.llm.endpoint = mock_failing_llm_server();
    config.llm.api_key_env = String::new();
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();

    let mut app = Headless::start(EngineConfig::new(Root::of::<App>())).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Chat").unwrap();
    app.wait_for("Conversation").unwrap();
    app.type_text("text:Ask about your screen memory", "will this fail?")
        .unwrap();
    app.press("Send").unwrap();
    app.wait_for("text:/endpoint returned 500/").unwrap();
    // The failed turn is rolled back and the draft is restored for retry.
    app.wait_for("No messages yet").unwrap();
    app.wait_for("text:will this fail?").unwrap();
    assert!(
        app.screen().matches("text:You").map(|m| !m).unwrap_or(true),
        "user bubble must not remain in the conversation"
    );

    let history = data.join("chat_history.json");
    for _ in 0..100 {
        if let Ok(raw) = std::fs::read_to_string(&history) {
            let saved: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(saved, serde_json::json!([]), "no dangling user turn");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("chat history was not persisted after the failed send");
}

fn iso_ms(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap()
        .to_rfc3339()
}

/// Seed the daemon log with one capture in each lifecycle state across the
/// last 24 hours, then check the Timeline bar's legend, keyboard focus, and
/// structured hover tooltips.
#[test]
fn timeline_activity_bar_explains_rolling_status_blocks() {
    use std::time::{Duration, SystemTime};

    use nsh_core::platform::{Idiom, Os};
    use nsh_engine::{Clock, ColorScheme, Environment, Points, Size};

    let (_guard, dir) = isolate("activity");
    let data = dir.join("data");
    std::fs::create_dir_all(data.join("leveldb")).unwrap();

    let now = chrono::Utc::now().timestamp_millis();
    let min = 60_000_i64;
    let hour = 60 * min;
    let started = now - 4 * hour;
    let processed_at = now - 2 * hour;
    let skipped_at = now - hour;
    let pending_at = now - 2 * min;

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let store =
            hyprrecal_desktop_native::daemon::store::Store::open(&data.join("leveldb")).unwrap();
        store.init().await.unwrap();
        store
            .append("daemon_start", started, &serde_json::json!({"pid": 1}))
            .await
            .unwrap();
        store
            .append(
                "capture_run",
                processed_at,
                &serde_json::json!({
                    "run_id": "run-processed",
                    "status": "changed",
                    "started_at": iso_ms(processed_at),
                    "diff": { "changed_pixels": 12, "regions": 1 },
                }),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_processed",
                processed_at + 5_000,
                &serde_json::json!({
                    "run_id": "run-processed",
                    "started_at": iso_ms(processed_at),
                    "outcome": "processed",
                    "reason": null,
                }),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_run",
                skipped_at,
                &serde_json::json!({
                    // The daemon's capture_run shape uses `id`.
                    "id": "run-skipped",
                    "status": "skipped",
                    "started_at": iso_ms(skipped_at),
                }),
            )
            .await
            .unwrap();
        store
            .append(
                "capture_run",
                pending_at,
                &serde_json::json!({
                    "run_id": "run-pending",
                    "status": "changed",
                    "started_at": iso_ms(pending_at),
                    "diff": { "changed_pixels": 8, "regions": 1 },
                }),
            )
            .await
            .unwrap();
        store.flush().await.unwrap();
        store.close().await.unwrap();
    });
    drop(rt);
    wait_until_log_readable(&data.join("leveldb"));

    let mut config = EngineConfig::new(Root::of::<App>());
    config.viewport = Size::new(Points(1280.0), Points(900.0));
    config.environment = Environment {
        color_scheme: ColorScheme::Light,
        os: Os::Linux,
        idiom: Idiom::Desktop,
        ..Environment::default()
    };
    config.clock = Clock::manual(SystemTime::now());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("HyprRecal").unwrap();
    app.press("Timeline").unwrap();
    app.wait_for("Last 24 hours").unwrap();
    app.wait_for("Capture runs").unwrap();
    // The capture-run list accepts both the daemon's `id` shape and `run_id`.
    app.wait_for("run-skipped").unwrap();
    for status in ["Inactive", "Skipped", "Pending", "Processed"] {
        app.wait_for(status).unwrap();
    }
    assert!(
        !app.shows("Daemon inactive — no data available"),
        "tooltips stay hidden until hovered or focused"
    );

    // Keyboard focus reaches each block and shows its explanation at once.
    let explanations = [
        "Daemon inactive — no data available",
        "Daemon active — no data available",
        "1 item remaining to process",
        "1 item skipped",
        "1 capture",
    ];
    let shown = |app: &Headless| explanations.iter().any(|text| app.shows(text));
    let mut focused = false;
    for _ in 0..96 {
        app.press_key("tab").unwrap();
        if shown(&app) {
            focused = true;
            break;
        }
    }
    assert!(
        focused,
        "Tab must reach the focusable activity blocks and open their tooltips"
    );
    assert!(app.shows("Daemon inactive — no data available"));
    // Moving focus to the next block replaces the previous explanation.
    app.press_key("tab").unwrap();
    assert!(!app.shows("Daemon inactive — no data available"));
    assert!(app.shows("Daemon active — no data available"));

    // Leaving the bar dismisses the focus tooltip.
    let mut left = false;
    for _ in 0..64 {
        app.press_key("tab").unwrap();
        if !shown(&app) {
            left = true;
            break;
        }
    }
    assert!(
        left,
        "moving focus off the bar closes the focused block's tooltip"
    );

    // Hover each status: structured tooltip counts and an update between
    // blocks (no stale tooltip content).
    app.hover("label:/^Pending:/").unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("1 item remaining to process").unwrap();
    app.wait_for("Captures").unwrap();
    app.wait_for("1 capture").unwrap();
    app.wait_for("Captured and waiting for processing").unwrap();

    app.hover("label:/^Skipped:/").unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("1 item skipped").unwrap();
    assert!(
        !app.shows("Captured and waiting for processing"),
        "the previous block's tooltip closes when the pointer moves"
    );

    app.hover("label:/^Processed:/").unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("1 capture").unwrap();
    app.wait_for("Captured and fully processed").unwrap();
    assert!(!app.shows("1 item skipped"));

    // Grey blocks distinguish a stopped daemon from an active daemon that
    // recorded no captures.
    app.hover("label:/^Inactive: Daemon inactive/ >> nth=0")
        .unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("Daemon inactive — no data available").unwrap();
    assert!(!app.shows("Captured and fully processed"));

    app.hover("label:/^Inactive: Daemon active/ >> nth=0")
        .unwrap();
    app.run_for(Duration::from_millis(220)).unwrap();
    app.wait_for("Daemon active — no data available").unwrap();

    assert_no_raw_dumps(&app);
}

#[test]
fn activity_theme_tokens_parse_in_light_and_dark() {
    let (theme, ignored) =
        nsh_base::Theme::from_json_lenient(include_str!("../theme.json")).unwrap();
    assert!(ignored.is_empty(), "theme.json ignored tokens: {ignored:?}");
    for name in [
        "activity-inactive",
        "activity-skipped",
        "activity-pending",
        "activity-processed",
    ] {
        let color = theme
            .color(name)
            .unwrap_or_else(|| panic!("theme token {name} must resolve"));
        assert!(color.light.a > 0.0, "{name} light color must be visible");
        assert!(color.dark.a > 0.0, "{name} dark color must be visible");
        assert_ne!(
            color.light, color.dark,
            "{name} must adapt between light and dark"
        );
    }
}
