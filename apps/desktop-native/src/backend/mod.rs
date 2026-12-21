pub mod captures;
pub mod chat;
pub mod config;
pub mod health;
pub mod models;
pub mod notes;
mod private_fs;
pub mod snapshot;
pub mod timeline;

use crate::daemon::activity::ActivityBlock;
use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Dashboard,
    Timeline,
    Projects,
    Summaries,
    Chat,
    Notes,
    Settings,
    Privacy,
}

impl Page {
    pub const ALL: [Page; 8] = [
        Page::Dashboard,
        Page::Timeline,
        Page::Projects,
        Page::Summaries,
        Page::Chat,
        Page::Notes,
        Page::Settings,
        Page::Privacy,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Page::Dashboard => "Dashboard",
            Page::Timeline => "Timeline",
            Page::Projects => "Projects",
            Page::Summaries => "Summaries",
            Page::Chat => "Chat",
            Page::Notes => "Notes",
            Page::Settings => "Settings",
            Page::Privacy => "Privacy / Data",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveStatus {
    pub ok: bool,
    pub message: String,
}

impl SaveStatus {
    pub fn ok(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: message.into(),
        }
    }
    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: message.into(),
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub page: Signal<Page>,
    pub refresh_tick: Signal<u64>,
    pub snapshot: Resource<Option<snapshot::UiSnapshot>, String>,
    pub health: Resource<Option<health::DaemonHealth>, String>,
    pub notes: Resource<Vec<notes::Note>, String>,
    pub descriptions: Resource<HashMap<String, captures::CaptureDescription>, String>,
    pub run_media: Resource<captures::RunMedia, String>,
    pub config_draft: Signal<Value>,
    pub config_loaded: Signal<bool>,
    pub config_error: Signal<Option<String>>,
    pub save_status: Signal<Option<SaveStatus>>,
    pub selected_note_id: Signal<Option<String>>,
    pub note_title: Signal<String>,
    pub note_content: Signal<String>,
    pub selected_run_id: Signal<Option<String>>,
    pub selected_time_ms: Signal<Option<i64>>,
    pub effective: Memo<timeline::TimelineAnchor>,
    pub run_description: Signal<String>,
    /// The run that `run_description` belongs to. Saving targets this run,
    /// not whatever the timeline anchor points at later.
    pub description_run_id: Signal<Option<String>>,
    /// Last saved value of the bound run, to detect a dirty draft.
    pub description_saved: Signal<String>,
    pub chat_messages: Signal<Vec<chat::ChatMessage>>,
    pub chat_input: Signal<String>,
    pub chat_busy: Signal<bool>,
    pub chat_error: Signal<Option<String>>,
    pub confirm_delete: Signal<bool>,
    pub daemon_autostarted: Signal<bool>,
    /// The app root's owner: long-lived tasks are spawned under it so a page
    /// re-render never cancels them.
    root: Owner,
}

impl AppState {
    /// Spawn a task owned by the app root, not by a transient page subtree.
    pub fn spawn_app(&self, future: impl std::future::Future<Output = ()> + 'static) {
        self.root.run(|| {
            spawn(future);
        });
    }

    /// Resources reload whenever their source changes. File/socket IO runs
    /// through `blocking`, so the engine thread never waits on it.
    #[allow(clippy::type_complexity)]
    fn init_resources(
        refresh_tick: Signal<u64>,
    ) -> (
        Resource<Option<snapshot::UiSnapshot>, String>,
        Resource<Option<health::DaemonHealth>, String>,
        Resource<Vec<notes::Note>, String>,
        Resource<HashMap<String, captures::CaptureDescription>, String>,
    ) {
        let snapshot = resource(
            move || Some(refresh_tick.get()),
            move |_tick, _info| async move {
                blocking(snapshot::load_snapshot)
                    .await
                    .map_err(|e| format!("snapshot task: {e}"))
                    .map(Some)
            },
        );
        let health = resource(
            move || Some(refresh_tick.get()),
            move |_tick, _info| async move {
                blocking(health::load_health)
                    .await
                    .map_err(|e| format!("health task: {e}"))
                    .map(Some)
            },
        );
        let notes = resource(
            move || Some(refresh_tick.get()),
            move |_tick, _info| async move {
                blocking(|| notes::load_notes().map_err(|e| e.to_string()))
                    .await
                    .map_err(|e| format!("notes task: {e}"))?
            },
        );
        let descriptions = resource(
            move || Some(refresh_tick.get()),
            move |_tick, _info| async move {
                blocking(|| Ok::<_, String>(captures::load_descriptions()))
                    .await
                    .map_err(|e| format!("descriptions task: {e}"))?
            },
        );
        (snapshot, health, notes, descriptions)
    }

    pub fn new() -> Self {
        let page = signal(Page::Dashboard);
        let refresh_tick = signal(0_u64);
        let config_draft = signal(Value::Null);
        let config_loaded = signal(false);
        let config_error = signal(None::<String>);
        let save_status = signal(None::<SaveStatus>);
        let selected_run_id = signal(None::<String>);
        let selected_time_ms = signal(None::<i64>);
        let run_description = signal(String::new());
        let (snapshot, health, notes, descriptions) = Self::init_resources(refresh_tick);
        let effective = computed(move || {
            snapshot.with(|value| {
                let snapshot = value.and_then(|inner| inner.as_ref());
                let (events, window): (&[Value], Option<&crate::daemon::activity::ActivityWindow>) =
                    match snapshot {
                        Some(s) => (s.events.as_slice(), Some(&s.activity)),
                        None => (&[], None),
                    };
                timeline::anchor(
                    events,
                    selected_run_id.get().as_deref(),
                    selected_time_ms.get(),
                    window,
                )
            })
        });
        let run_media = resource(
            move || effective.get().run_id,
            move |run_id, _info| async move {
                blocking(move || captures::load_run_media(&run_id).map_err(|e| e.to_string()))
                    .await
                    .map_err(|e| format!("media task: {e}"))?
            },
        );
        // Load the saved description only when the focused run changes. A
        // periodic snapshot refresh must not overwrite an in-progress edit,
        // and a dirty draft stays bound to its own run until it is saved.
        let description_run_id = signal(None::<String>);
        let description_saved = signal(String::new());
        effect(move || {
            let Some(run_id) = effective.get().run_id else {
                return;
            };
            if description_run_id.get_untracked().as_deref() == Some(run_id.as_str()) {
                return;
            }
            let Some(descriptions) = descriptions.get() else {
                return;
            };
            let dirty = description_run_id.get_untracked().is_some()
                && run_description.get_untracked() != description_saved.get_untracked();
            if dirty {
                return;
            }
            let description = descriptions
                .get(&run_id)
                .map(|d| d.description.clone())
                .unwrap_or_default();
            run_description.set(description.clone());
            description_saved.set(description);
            description_run_id.set(Some(run_id));
        });

        let state = Self {
            page,
            refresh_tick,
            snapshot,
            health,
            notes,
            descriptions,
            run_media,
            config_draft,
            config_loaded,
            config_error,
            save_status,
            selected_note_id: signal(None),
            note_title: signal(String::new()),
            note_content: signal(String::new()),
            selected_run_id,
            selected_time_ms,
            effective,
            run_description,
            description_run_id,
            description_saved,
            chat_messages: signal(Vec::new()),
            chat_input: signal(String::new()),
            chat_busy: signal(false),
            chat_error: signal(None),
            confirm_delete: signal(false),
            daemon_autostarted: signal(false),
            root: Owner::current(),
        };
        state.load_config();
        state.load_chat_history();
        state.start_polling();
        state.maybe_autostart_daemon();
        state
    }

    pub fn refresh(&self) {
        self.refresh_tick.update(|n| *n += 1);
    }

    fn start_polling(&self) {
        let tick = self.refresh_tick;
        self.spawn_app(async move {
            loop {
                timer(Duration::from_secs(5)).await;
                tick.update(|n| *n += 1);
            }
        });
    }

    pub fn load_config(&self) {
        self.load_config_inner(false);
    }

    /// Reload from disk, replacing any unsaved edits in the form.
    pub fn reload_config(&self) {
        self.load_config_inner(true);
    }

    fn load_config_inner(&self, force: bool) {
        let config_loaded = self.config_loaded;
        let config_draft = self.config_draft;
        let config_error = self.config_error;
        self.spawn_app(async move {
            let res = blocking(|| config::load_config_value().map_err(|e| e.to_string())).await;
            match res {
                Ok(Ok(value)) => {
                    if force || !config_loaded.get() || config_draft.get().is_null() {
                        config_draft.set(value);
                    }
                    config_loaded.set(true);
                    config_error.set(None);
                }
                Ok(Err(e)) => config_error.set(Some(e)),
                Err(e) => config_error.set(Some(format!("config task: {e}"))),
            }
        });
    }

    pub fn save_config(&self) {
        let this = self.clone();
        let draft = self.config_draft.get();
        self.save_status.set(None);
        self.spawn_app(async move {
            match blocking(move || config::save_config_value(&draft).map_err(|e| format!("{e:#}")))
                .await
            {
                Ok(Ok(outcome)) => {
                    this.config_draft.set(outcome.saved);
                    this.save_status.set(Some(match outcome.reload_error {
                        Some(error) => SaveStatus::err(format!(
                            "Settings saved to config.json, but daemon reload failed: {error}"
                        )),
                        None => {
                            SaveStatus::ok("Settings saved to config.json. Daemon reload signaled.")
                        }
                    }));
                    this.refresh();
                }
                Ok(Err(e)) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Save failed: {e}")))),
                Err(e) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Save task failed: {e}")))),
            }
        });
    }

    /// Start the daemon in-process (same binary) unless one is running.
    pub fn maybe_autostart_daemon(&self) {
        if self.daemon_autostarted.get() {
            return;
        }
        self.daemon_autostarted.set(true);
        let this = self.clone();
        self.spawn_app(async move {
            let health = blocking(health::load_health).await;
            if let Ok(h) = health
                && h.daemon_running
            {
                return;
            }
            // A live socket answers even when the pid file is missing.
            let live = blocking(snapshot::load_snapshot).await;
            if let Ok(s) = live
                && s.source == "daemon-socket"
                && s.pid.is_some()
            {
                return;
            }
            // Escape hatch for headless screenshots/tests or an external daemon.
            if std::env::var("HYPRRECAL_NO_EMBEDDED_DAEMON")
                .ok()
                .as_deref()
                == Some("1")
            {
                return;
            }
            this.start_daemon_internal(true);
        });
    }

    pub fn start_daemon(&self) {
        self.start_daemon_internal(false);
    }

    /// Show one status message on the Settings page banner.
    pub fn set_status(&self, status: SaveStatus) {
        self.save_status.set(Some(status));
    }

    fn start_daemon_internal(&self, quiet: bool) {
        if !quiet {
            self.save_status
                .set(Some(SaveStatus::ok("Starting daemon in background...")));
        }
        let this = self.clone();
        self.spawn_app(async move {
            // The daemon runs on a blocking thread; its result comes back to
            // this task, so signals are only touched on the engine thread.
            let result = blocking(|| {
                let paths = crate::adapters::runtime::paths_from_env();
                let cfg = crate::daemon::config::Config::load_or_default(&paths.config_path)
                    .map_err(|e| format!("Config load failed: {e}"))?;
                let clock: std::sync::Arc<dyn crate::daemon::ports::Clock> =
                    std::sync::Arc::new(crate::adapters::runtime::SystemClock);
                crate::daemon::run::run_with(cfg, paths.config_path.clone(), paths, clock)
                    .map_err(|e| format!("Daemon exited: {e:#}"))
            })
            .await;
            match result {
                Ok(Ok(())) => this
                    .save_status
                    .set(Some(SaveStatus::ok("Daemon stopped."))),
                Ok(Err(e)) => this.save_status.set(Some(SaveStatus::err(e))),
                Err(e) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Daemon task failed: {e}")))),
            }
            this.refresh();
        });
        // Refresh after a moment to pick up socket/pid.
        let this2 = self.clone();
        self.spawn_app(async move {
            timer(Duration::from_millis(1200)).await;
            this2.refresh();
        });
    }

    pub fn new_note(&self) {
        self.selected_note_id.set(None);
        self.note_title.set(String::new());
        self.note_content.set(String::new());
        self.save_status
            .set(Some(SaveStatus::ok("New note draft.")));
    }

    pub fn edit_note(&self, note: &notes::Note) {
        self.selected_note_id.set(Some(note.id.clone()));
        self.note_title.set(note.title.clone());
        self.note_content.set(note.content.clone());
        self.page.set(Page::Notes);
    }

    pub fn save_note(&self) {
        let this = self.clone();
        let id = self.selected_note_id.get().unwrap_or_default();
        let title = self.note_title.get();
        let content = self.note_content.get();
        self.spawn_app(async move {
            let note = notes::Note {
                id,
                title,
                content,
                project_id: None,
                created_at: String::new(),
                updated_at: String::new(),
                version: 0,
                source: "gui".into(),
            };
            match blocking(move || notes::upsert_note(note).map_err(|e| e.to_string())).await {
                Ok(Ok(saved)) => {
                    this.selected_note_id.set(Some(saved.id));
                    this.save_status.set(Some(SaveStatus::ok("Note saved.")));
                    this.refresh();
                }
                Ok(Err(e)) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Note save failed: {e}")))),
                Err(e) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Note task failed: {e}")))),
            }
        });
    }

    pub fn delete_note(&self) {
        let id = self.selected_note_id.get().unwrap_or_default();
        if id.is_empty() {
            self.save_status
                .set(Some(SaveStatus::err("No note selected.")));
            return;
        }
        let this = self.clone();
        self.spawn_app(async move {
            match blocking(move || notes::delete_note(&id).map_err(|e| e.to_string())).await {
                Ok(Ok(())) => {
                    this.selected_note_id.set(None);
                    this.note_title.set(String::new());
                    this.note_content.set(String::new());
                    this.save_status.set(Some(SaveStatus::ok("Note deleted.")));
                    this.refresh();
                }
                Ok(Err(e)) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Delete failed: {e}")))),
                Err(e) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Delete task failed: {e}")))),
            }
        });
    }

    /// Pick a capture run for the screenshot stage and update the selected
    /// time to the run's timestamp.
    pub fn select_run(&self, run_id: String) {
        let time_ms = self.snapshot.with(|value| {
            value.and_then(|inner| inner.as_ref()).and_then(|s| {
                timeline::capture_runs(&s.events)
                    .into_iter()
                    .find(|run| run.run_id == run_id)
                    .map(|run| run.time_ms)
            })
        });
        if let Some(time_ms) = time_ms {
            self.selected_time_ms.set(Some(time_ms));
        }
        self.selected_run_id.set(Some(run_id));
    }

    /// Select one activity block. The block anchors the stage to its newest
    /// capture run, or leaves the stage without a run when the block has none.
    pub fn select_block(&self, block: &ActivityBlock) {
        let latest = self.snapshot.with(|value| {
            let snapshot = value.and_then(|inner| inner.as_ref())?;
            let runs = timeline::capture_runs(&snapshot.events);
            timeline::latest_run_in_block(&runs, block, snapshot.activity.window_end_ms).cloned()
        });
        self.selected_time_ms.set(Some(block.start_ms));
        self.selected_run_id.set(latest.map(|run| run.run_id));
    }

    pub fn save_run_description(&self) {
        let Some(run_id) = self
            .description_run_id
            .get()
            .or_else(|| self.effective.get().run_id)
        else {
            self.save_status
                .set(Some(SaveStatus::err("No capture run selected.")));
            return;
        };
        let description = self.run_description.get();
        let saved = description.clone();
        let this = self.clone();
        self.spawn_app(async move {
            let result = blocking(move || {
                captures::save_description(run_id, description, captures::DescriptionSource::User)
                    .map_err(|e| e.to_string())
            })
            .await;
            match result {
                Ok(Ok(_)) => {
                    this.description_saved.set(saved);
                    this.save_status
                        .set(Some(SaveStatus::ok("Capture description saved.")));
                    this.refresh();
                }
                Ok(Err(e)) => this.save_status.set(Some(SaveStatus::err(format!(
                    "Description save failed: {e}"
                )))),
                Err(e) => this.save_status.set(Some(SaveStatus::err(format!(
                    "Description task failed: {e}"
                )))),
            }
        });
    }

    fn load_chat_history(&self) {
        let messages = self.chat_messages;
        self.spawn_app(async move {
            if let Ok(history) = blocking(chat::load_history).await {
                messages.set(history);
            }
        });
    }

    /// Send the draft to the configured LLM with local context, running any
    /// tool calls it asks for (bounded rounds), then persist the transcript.
    pub fn send_chat(&self) {
        if self.chat_busy.get() {
            return;
        }
        let draft = self.chat_input.get();
        if draft.trim().is_empty() {
            return;
        }
        let snapshot = self.snapshot.get().flatten();
        let context = chat::context_from_snapshot(snapshot.as_ref());
        let events = snapshot
            .as_ref()
            .map(|snapshot| snapshot.events.clone())
            .unwrap_or_default();
        let snapshot_events = std::sync::Arc::new(events);
        let mut history = self.chat_messages.get();
        let prior_len = history.len();
        history.push(chat::ChatMessage::user(draft.clone()));
        self.chat_messages.set(history);
        self.chat_input.set(String::new());
        self.chat_error.set(None);
        self.chat_busy.set(true);
        self.spawn_app(run_chat_turn(
            self.clone(),
            draft,
            prior_len,
            context,
            snapshot_events,
        ));
    }

    pub fn clear_chat(&self) {
        self.chat_messages.set(Vec::new());
        self.chat_error.set(None);
        self.spawn_app(async move {
            let _ = blocking(|| chat::save_history(&[])).await;
        });
    }

    /// Export the current local snapshot (redacted config, events, health)
    /// to a timestamped JSON file in the data directory.
    pub fn export_data(&self) {
        let snapshot = self.snapshot.get().flatten();
        let health = self.health.get().flatten();
        let this = self.clone();
        self.spawn_app(async move {
            let result = blocking(move || -> Result<String, String> {
                let dir = crate::adapters::runtime::paths_from_env().data_dir;
                let path = dir.join(format!(
                    "export-{}.json",
                    chrono::Utc::now().format("%Y%m%d-%H%M%S")
                ));
                let doc = serde_json::json!({
                    "exportedAt": chrono::Utc::now().to_rfc3339(),
                    "snapshot": snapshot,
                    "health": health,
                });
                private_fs::write_atomic(
                    &path,
                    serde_json::to_string_pretty(&doc)
                        .map_err(|e| e.to_string())?
                        .as_bytes(),
                )
                .map_err(|e| e.to_string())?;
                Ok(path.display().to_string())
            })
            .await;
            match result {
                Ok(Ok(path)) => this
                    .save_status
                    .set(Some(SaveStatus::ok(format!("Exported to {path}")))),
                Ok(Err(e)) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Export failed: {e}")))),
                Err(e) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Export task failed: {e}")))),
            }
        });
    }

    /// Delete the local event log, refusing while the daemon holds it. The
    /// UI requires a second press (`confirm_delete`) before calling this.
    pub fn delete_event_log(&self) {
        if self.confirm_delete.get() {
            self.confirm_delete.set(false);
            let this = self.clone();
            self.spawn_app(async move {
                let result = blocking(|| -> Result<(), String> {
                    let paths = crate::adapters::runtime::paths_from_env();
                    let config = if paths.config_path.exists() {
                        crate::daemon::config::Config::load(&paths.config_path)
                            .map_err(|e| format!("Cannot verify the daemon is stopped: {e}"))?
                    } else {
                        crate::daemon::config::Config::default()
                    };
                    let path = config.event_log_dir_in(&paths.data_dir);
                    // Hold the same exclusive lock the daemon takes before
                    // opening LevelDB across the liveness probe and deletion.
                    // A daemon cannot start in between, and a live daemon or
                    // another deletion makes acquisition fail closed.
                    let _lock = crate::daemon::lock::EventLogLock::try_acquire(&path)
                        .map_err(|e| format!("Cannot delete the event log: {e}"))?;
                    // Fresh synchronous probe under the lock; cached UI health
                    // can be stale or unknown while loading.
                    let running = health::probe_daemon_running_with(&config)
                        .map_err(|e| format!("Cannot verify the daemon is stopped: {e}"))?;
                    if running {
                        return Err("Stop the daemon before deleting its event log.".into());
                    }
                    match std::fs::remove_dir_all(&path) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(error) => Err(error.to_string()),
                    }
                })
                .await;
                match result {
                    Ok(Ok(())) => {
                        this.save_status
                            .set(Some(SaveStatus::ok("Local event log deleted.")));
                        this.refresh();
                    }
                    Ok(Err(e)) => this
                        .save_status
                        .set(Some(SaveStatus::err(format!("Delete failed: {e}")))),
                    Err(e) => this
                        .save_status
                        .set(Some(SaveStatus::err(format!("Delete task failed: {e}")))),
                }
            });
        } else {
            self.confirm_delete.set(true);
            self.save_status.set(Some(SaveStatus::err(
                "Press again to delete the local event log (irreversible).",
            )));
        }
    }
}

struct ChatSetup {
    allowed_tools: Vec<String>,
    tools: Vec<chat::ToolSpec>,
    mcp_client: Option<crate::adapters::mcp::McpClient>,
}

async fn setup_chat(this: &AppState) -> ChatSetup {
    let cfg = blocking(|| {
        let paths = crate::adapters::runtime::paths_from_env();
        crate::daemon::config::Config::load_or_default(&paths.config_path)
            .map_err(|e| e.to_string())
    })
    .await
    .ok()
    .and_then(std::result::Result::ok);
    let allowed_tools = cfg
        .as_ref()
        .map(|c| c.chat.allowed_tools.clone())
        .unwrap_or_default();
    let mut tools = cfg.as_ref().map(chat::local_tool_specs).unwrap_or_default();
    let mut mcp_client = None;
    if let Some(cfg) = &cfg
        && cfg.mcp.enabled
    {
        let secrets: std::sync::Arc<dyn crate::daemon::ports::SecretSource> =
            std::sync::Arc::new(crate::adapters::runtime::EnvSecrets);
        match crate::adapters::mcp::McpClient::new(&cfg.mcp, secrets) {
            Ok(client) => match client.list_tools(&allowed_tools).await {
                Ok(list) => {
                    tools.extend(list.iter().map(chat::ToolSpec::from_mcp));
                    mcp_client = Some(client);
                }
                Err(e) => this.chat_error.set(Some(format!("MCP: {e:#}"))),
            },
            Err(e) => this.chat_error.set(Some(format!("MCP: {e:#}"))),
        }
    }
    ChatSetup {
        allowed_tools,
        tools,
        mcp_client,
    }
}

async fn tool_output(
    call: &chat::ToolCall,
    mcp_client: &Option<crate::adapters::mcp::McpClient>,
    allowed_tools: &[String],
    snapshot_events: &Arc<Vec<Value>>,
) -> String {
    if crate::adapters::mcp::McpTool::parse_qualified(&call.name).is_some() {
        match mcp_client {
            Some(client) => client
                .call_tool(&call.name, &call.arguments, allowed_tools)
                .await
                .unwrap_or_else(|e| format!("MCP error: {e:#}")),
            None => "MCP error: no MCP client".into(),
        }
    } else {
        let name = call.name.clone();
        let arguments = call.arguments.clone();
        let allowed = allowed_tools.to_vec();
        let events = Arc::clone(snapshot_events);
        match blocking(move || chat::execute_local_tool(&name, &arguments, &allowed, &events)).await
        {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => format!("tool error: {e:#}"),
            Err(e) => format!("tool task: {e}"),
        }
    }
}

async fn run_chat_turn(
    this: AppState,
    draft: String,
    prior_len: usize,
    context: String,
    snapshot_events: Arc<Vec<Value>>,
) {
    let ChatSetup {
        allowed_tools,
        tools,
        mcp_client,
    } = setup_chat(&this).await;
    let mut pending_tool_calls = false;
    let mut failed = false;
    for _round in 0..chat::MAX_TOOL_ROUNDS {
        let history_now = this.chat_messages.get();
        let context_now = context.clone();
        let tools_now = tools.clone();
        let result = blocking(move || {
            chat::send(&history_now, &context_now, &tools_now).map_err(|e| format!("{e:#}"))
        })
        .await;
        let reply = match result {
            Ok(Ok(reply)) => reply,
            Ok(Err(e)) => {
                this.chat_error.set(Some(e));
                failed = true;
                break;
            }
            Err(e) => {
                this.chat_error.set(Some(format!("chat task: {e}")));
                failed = true;
                break;
            }
        };
        if reply.tool_calls.is_empty() {
            pending_tool_calls = false;
            this.chat_messages
                .update(|messages| messages.push(chat::ChatMessage::assistant(reply.content)));
            break;
        }
        pending_tool_calls = true;
        let calls = reply.tool_calls.clone();
        this.chat_messages.update(|messages| {
            messages.push(chat::ChatMessage::assistant_tool_calls(
                reply.content,
                calls.clone(),
            ))
        });
        for call in calls {
            let output = tool_output(&call, &mcp_client, &allowed_tools, &snapshot_events).await;
            this.chat_messages
                .update(|messages| messages.push(chat::ChatMessage::tool_result(&call, output)));
        }
    }
    if pending_tool_calls {
        this.chat_messages
            .update(|messages| messages.push(chat::ChatMessage::assistant(chat::TOOL_LIMIT_REPLY)));
    }
    if failed {
        // An aborted turn must not leave a dangling user message (or
        // partial tool rounds) that would replay on reload. Drop the
        // whole turn and give the draft back when the input is still
        // empty so the user can retry.
        this.chat_messages.update(|messages| {
            if messages.len() > prior_len {
                messages.truncate(prior_len);
            }
        });
        if this.chat_input.get().is_empty() {
            this.chat_input.set(draft);
        }
    }
    let messages = this.chat_messages.get();
    let _ = blocking(move || chat::save_history(&messages)).await;
    this.chat_busy.set(false);
}
