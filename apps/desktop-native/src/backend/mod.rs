pub mod captures;
pub mod chat;
pub mod config;
pub mod health;
pub mod models;
pub mod notes;
pub mod providers;
pub mod snapshot;
pub mod timeline;

use crate::daemon::activity::ActivityBlock;
use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Timeline,
    Dashboard,
    Projects,
    Summaries,
    Copilot,
    Privacy,
    Settings,
}

impl Page {
    /// Primary navigation order. Timeline is first and the default landing.
    pub const ALL: [Page; 7] = [
        Page::Timeline,
        Page::Dashboard,
        Page::Projects,
        Page::Summaries,
        Page::Copilot,
        Page::Privacy,
        Page::Settings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Page::Timeline => "Timeline",
            Page::Dashboard => "Dashboard",
            Page::Projects => "Projects",
            Page::Summaries => "Summaries",
            Page::Copilot => "Copilot",
            Page::Privacy => "Privacy / Data",
            Page::Settings => "Settings",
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

/// Serializes chat store persistence from the engine task so snapshots are
/// captured in write order and an older action cannot overwrite a newer one.
static CHAT_STORE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
pub(crate) mod test_env {
    use std::sync::{Mutex, MutexGuard};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Serialize tests that mutate the process-global data directory.
    pub(crate) fn lock() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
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
    /// Page-owned tab keys. Each page opens on its first tab.
    pub projects_tab: Signal<&'static str>,
    pub summaries_tab: Signal<&'static str>,
    pub copilot_tab: Signal<&'static str>,
    pub privacy_tab: Signal<&'static str>,
    pub settings_tab: Signal<&'static str>,
    /// Growth controls for Projects.
    pub projects_query: Signal<String>,
    pub projects_status: Signal<&'static str>,
    pub projects_limit: Signal<usize>,
    /// Growth controls for Summaries and memory insights.
    pub summaries_query: Signal<String>,
    pub summaries_period: Signal<&'static str>,
    pub summaries_from: Signal<String>,
    pub summaries_to: Signal<String>,
    pub summaries_limit: Signal<usize>,
    pub memory_query: Signal<String>,
    pub memory_confidence: Signal<&'static str>,
    pub memory_from: Signal<String>,
    pub memory_to: Signal<String>,
    pub memory_limit: Signal<usize>,
    pub chat_messages: Signal<Vec<chat::ChatMessage>>,
    pub chat_sessions: Signal<Vec<chat::ChatSession>>,
    pub active_session_id: Signal<Option<String>>,
    pub chat_session_query: Signal<String>,
    pub chat_show_archived: Signal<bool>,
    pub chat_confirm_delete: Signal<Option<String>>,
    pub chat_message_limit: Signal<usize>,
    pub chat_input: Signal<String>,
    pub chat_busy: Signal<bool>,
    pub chat_error: Signal<Option<String>>,
    pub confirm_delete: Signal<bool>,
    /// Growth controls for Copilot notes.
    pub notes_query: Signal<String>,
    pub notes_project_filter: Signal<String>,
    pub notes_from: Signal<String>,
    pub notes_show_archived: Signal<bool>,
    pub notes_limit: Signal<usize>,
    pub note_confirm_delete: Signal<bool>,
    /// Growth controls for Timeline history and capture filtering.
    pub timeline_day: Signal<String>,
    pub timeline_jump_date: Signal<String>,
    pub timeline_date_error: Signal<Option<String>>,
    pub timeline_app_filter: Signal<String>,
    pub timeline_project_filter: Signal<String>,
    pub timeline_status_filter: Signal<&'static str>,
    pub timeline_region_filter: Signal<&'static str>,
    pub timeline_ocr_query: Signal<String>,
    pub timeline_list_limit: Signal<usize>,
    pub daemon_autostarted: Signal<bool>,
    /// Provider choices per Settings section, loaded from models.dev metadata.
    pub provider_catalog: Signal<providers::ProviderCatalog>,
    /// Last state of the models.dev provider-catalog refresh.
    pub provider_catalog_status: Signal<providers::CatalogStatus>,
    /// Models and defaults per provider section keyed by `"<section>:<provider>"`.
    pub provider_models: Signal<std::collections::BTreeMap<String, providers::SectionModels>>,
    /// The app root's owner: long-lived tasks are spawned under it so a page
    /// re-render never cancels them.
    root: Owner,
}

fn set_draft_value(draft: Signal<Value>, path: &[&str], next: Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut root = draft.get();
    if !root.is_object() {
        root = Value::Object(Default::default());
    }
    let mut cursor = &mut root;
    for key in parents {
        let Some(object) = cursor.as_object_mut() else {
            return;
        };
        cursor = object
            .entry((*key).to_string())
            .or_insert_with(|| Value::Object(Default::default()));
        if !cursor.is_object() {
            *cursor = Value::Object(Default::default());
        }
    }
    if let Some(object) = cursor.as_object_mut() {
        object.insert((*last).to_string(), next);
    }
    draft.set(root);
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
        let page = signal(Page::Timeline);
        let refresh_tick = signal(0_u64);
        let config_draft = signal(Value::Null);
        let config_loaded = signal(false);
        let config_error = signal(None::<String>);
        let save_status = signal(None::<SaveStatus>);
        let selected_run_id = signal(None::<String>);
        let selected_time_ms = signal(None::<i64>);
        let run_description = signal(String::new());
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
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
            projects_tab: signal("inferred"),
            summaries_tab: signal("list"),
            copilot_tab: signal("chat"),
            privacy_tab: signal("rules"),
            settings_tab: signal("capture"),
            projects_query: signal(String::new()),
            projects_status: signal("all"),
            projects_limit: signal(20_usize),
            summaries_query: signal(String::new()),
            summaries_period: signal("all"),
            summaries_from: signal(String::new()),
            summaries_to: signal(String::new()),
            summaries_limit: signal(10_usize),
            memory_query: signal(String::new()),
            memory_confidence: signal("all"),
            memory_from: signal(String::new()),
            memory_to: signal(String::new()),
            memory_limit: signal(10_usize),
            chat_messages: signal(Vec::new()),
            chat_sessions: signal(Vec::new()),
            active_session_id: signal(None),
            chat_session_query: signal(String::new()),
            chat_show_archived: signal(false),
            chat_confirm_delete: signal(None),
            chat_message_limit: signal(30_usize),
            chat_input: signal(String::new()),
            chat_busy: signal(false),
            chat_error: signal(None),
            confirm_delete: signal(false),
            notes_query: signal(String::new()),
            notes_project_filter: signal(String::new()),
            notes_from: signal(String::new()),
            notes_show_archived: signal(false),
            notes_limit: signal(50_usize),
            note_confirm_delete: signal(false),
            timeline_day: signal(today),
            timeline_jump_date: signal(String::new()),
            timeline_date_error: signal(None),
            timeline_app_filter: signal(String::new()),
            timeline_project_filter: signal(String::new()),
            timeline_status_filter: signal("all"),
            timeline_region_filter: signal("all"),
            timeline_ocr_query: signal(String::new()),
            timeline_list_limit: signal(10_usize),
            daemon_autostarted: signal(false),
            provider_catalog: signal(providers::ProviderCatalog::default()),
            provider_catalog_status: signal(providers::CatalogStatus::default()),
            provider_models: signal(std::collections::BTreeMap::new()),
            root: Owner::current(),
        };
        state.load_config();
        state.load_provider_catalog();
        state.load_chat_history();
        state.start_polling();
        state.maybe_autostart_daemon();
        state
    }

    pub fn refresh(&self) {
        self.refresh_tick.update(|n| *n += 1);
    }

    /// Load the provider catalog from cached models.dev metadata or the
    /// bundled snapshot off the UI thread.
    pub fn load_provider_catalog(&self) {
        let catalog = self.provider_catalog;
        let status = self.provider_catalog_status;
        self.spawn_app(async move {
            let result = blocking(|| {
                let data_dir = crate::adapters::runtime::paths_from_env().data_dir;
                providers::load_catalog(&data_dir)
            })
            .await;
            match result {
                Ok(catalog_value) => {
                    catalog.set(catalog_value);
                    status.update(|state| {
                        state.loading = false;
                        state.error = None;
                    });
                }
                Err(error) => {
                    status.update(|state| {
                        state.loading = false;
                        state.error = Some(format!("provider catalog task: {error}"));
                    });
                }
            }
        });
    }

    /// Refresh the models.dev provider index over HTTPS, keeping the previous
    /// catalog on failure.
    pub fn refresh_provider_catalog(&self) {
        self.provider_catalog_status.update(|state| {
            state.loading = true;
            state.error = None;
        });
        let catalog = self.provider_catalog;
        let status = self.provider_catalog_status;
        self.spawn_app(async move {
            let result = blocking(|| {
                let data_dir = crate::adapters::runtime::paths_from_env().data_dir;
                providers::refresh_catalog(&data_dir).map_err(|error| format!("{error:#}"))
            })
            .await;
            status.update(|state| state.loading = false);
            match result {
                Ok(Ok(catalog_value)) => {
                    catalog.set(catalog_value);
                    status.update(|state| state.error = None);
                }
                Ok(Err(error)) => status.update(|state| state.error = Some(error)),
                Err(error) => status.update(|state| {
                    state.error = Some(format!("provider catalog task: {error}"));
                }),
            }
        });
    }

    /// Load cached or bundled models.dev models for the section's current
    /// built-in provider without making a network request.
    pub fn ensure_provider_models(&self, section: &'static str) {
        let draft = self.config_draft.get();
        let Some(category) = crate::daemon::providers::Category::from_key(section) else {
            return;
        };
        let Some(section_value) = draft.get(section) else {
            return;
        };
        let provider = providers::draft_provider(category, section_value);
        if provider == "local" || crate::daemon::providers::is_custom(&provider) {
            return;
        }
        let key = format!("{section}:{provider}");
        if self
            .provider_models
            .get()
            .get(&key)
            .is_some_and(|entry| entry.provider == provider)
        {
            return;
        }
        let store = self.provider_models;
        store.update(|map| {
            map.insert(
                key.clone(),
                providers::SectionModels {
                    provider: provider.clone(),
                    loading: true,
                    ..providers::SectionModels::default()
                },
            );
        });
        self.spawn_app(async move {
            let provider_task = provider.clone();
            let result = blocking(move || {
                let data_dir = crate::adapters::runtime::paths_from_env().data_dir;
                providers::load_models(category, &provider_task, &data_dir)
                    .map_err(|error| format!("{error:#}"))
            })
            .await;
            store.update(|map| {
                let entry = map.entry(key).or_default();
                entry.provider = provider;
                entry.loading = false;
                match result {
                    Ok(Ok(snapshot)) => {
                        entry.models = snapshot.models;
                        entry.default_model = snapshot.default_model;
                        entry.dimensions = snapshot.dimensions;
                        entry.error = None;
                    }
                    Ok(Err(error)) => entry.error = Some(error),
                    Err(error) => entry.error = Some(format!("model load task: {error}")),
                }
            });
        });
    }

    /// Apply the selected provider's API-key env var, default model, and
    /// embedding dimensions after the provider field is updated in the draft.
    pub fn apply_provider_defaults(
        &self,
        section: &'static str,
        category: crate::daemon::providers::Category,
        provider: &str,
    ) {
        let provider = crate::daemon::providers::normalized_provider(provider).to_string();
        if provider == "local" {
            return;
        }
        let env = self
            .provider_catalog
            .get()
            .find(category, &provider)
            .map(|option| option.api_key_env.clone())
            .filter(|env| !env.is_empty());
        if let Some(env) = env {
            set_draft_value(
                self.config_draft,
                &[section, "api_key_env"],
                Value::String(env),
            );
        }
        self.ensure_provider_models(section);
        let draft = self.config_draft;
        let provider_task = provider.clone();
        // Values the async defaults may write. If the user edits one while the
        // task runs, keep the edit instead of overwriting it.
        let before = draft.get();
        let expected_key_env = before
            .get(section)
            .and_then(|value| value.get("api_key_env"))
            .cloned();
        let expected_model = before
            .get(section)
            .and_then(|value| value.get("model"))
            .cloned();
        let expected_dimensions = before
            .get("embeddings")
            .and_then(|value| value.get("dimensions"))
            .cloned();
        self.spawn_app(async move {
            let provider_for_task = provider_task.clone();
            let result = blocking(move || {
                let data_dir = crate::adapters::runtime::paths_from_env().data_dir;
                providers::provider_defaults(category, &provider_for_task, &data_dir)
                    .map_err(|error| format!("{error:#}"))
            })
            .await;
            let Ok(Ok(defaults)) = result else {
                return;
            };
            let current = draft.get();
            let still_selected = current.get(section).is_some_and(|section_value| {
                providers::draft_provider(category, section_value) == provider_task
            });
            if !still_selected {
                return;
            }
            let section_now = current.get(section);
            let key_env_unchanged =
                section_now.and_then(|value| value.get("api_key_env")) == expected_key_env.as_ref();
            let model_unchanged =
                section_now.and_then(|value| value.get("model")) == expected_model.as_ref();
            let dimensions_unchanged = current
                .get("embeddings")
                .and_then(|value| value.get("dimensions"))
                == expected_dimensions.as_ref();
            if !defaults.api_key_env.is_empty() && key_env_unchanged {
                set_draft_value(
                    draft,
                    &[section, "api_key_env"],
                    Value::String(defaults.api_key_env),
                );
            }
            if let Some(model) = defaults.model
                && model_unchanged
            {
                set_draft_value(draft, &[section, "model"], Value::String(model));
            }
            if category == crate::daemon::providers::Category::Embeddings
                && let Some(dimensions) = defaults.dimensions
                && dimensions_unchanged
            {
                set_draft_value(
                    draft,
                    &["embeddings", "dimensions"],
                    Value::Number((dimensions as u64).into()),
                );
            }
        });
    }

    /// Refresh the provider's models.dev shard over HTTPS in the background.
    /// Keeps cached or bundled models visible while loading and after errors.
    pub fn fetch_provider_models(&self, section: &'static str) {
        let draft = self.config_draft.get();
        let Some(category) = crate::daemon::providers::Category::from_key(section) else {
            return;
        };
        let Some(section_value) = draft.get(section) else {
            return;
        };
        let provider = providers::draft_provider(category, section_value);
        if provider == "local" || crate::daemon::providers::is_custom(&provider) {
            return;
        }
        let key = format!("{section}:{provider}");
        let store = self.provider_models;
        store.update(|map| {
            let entry = map.entry(key.clone()).or_default();
            entry.provider = provider.clone();
            entry.loading = true;
            entry.error = None;
        });
        self.spawn_app(async move {
            let provider_task = provider.clone();
            let result = blocking(move || {
                let data_dir = crate::adapters::runtime::paths_from_env().data_dir;
                match providers::refresh_models(category, &provider_task, &data_dir) {
                    Ok(snapshot) => Ok(snapshot),
                    Err(error) => {
                        let fallback =
                            providers::load_models(category, &provider_task, &data_dir).ok();
                        Err(Box::new((format!("{error:#}"), fallback)))
                    }
                }
            })
            .await;
            store.update(|map| {
                let entry = map.entry(key).or_default();
                entry.provider = provider;
                entry.loading = false;
                match result {
                    Ok(Ok(snapshot)) => {
                        entry.models = snapshot.models;
                        entry.default_model = snapshot.default_model;
                        entry.dimensions = snapshot.dimensions;
                        entry.error = None;
                    }
                    Ok(Err(error)) => {
                        let (error, fallback) = *error;
                        if let Some(snapshot) = fallback {
                            entry.models = snapshot.models;
                            entry.default_model = snapshot.default_model;
                            entry.dimensions = snapshot.dimensions;
                        }
                        entry.error = Some(error);
                    }
                    Err(error) => entry.error = Some(format!("model fetch task: {error}")),
                }
            });
        });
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
                let metadata =
                    crate::adapters::metadata::FileModelMetadata::new(paths.data_dir.clone());
                let cfg =
                    crate::adapters::config_store::load_or_default(&paths.config_path, &metadata)
                        .map_err(|e| format!("Config load failed: {e}"))?;
                let clock: std::sync::Arc<dyn crate::daemon::ports::Clock> =
                    std::sync::Arc::new(crate::adapters::runtime::SystemClock);
                crate::composition::run_with(cfg, paths.config_path.clone(), paths, clock)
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
        self.note_confirm_delete.set(false);
        self.save_status
            .set(Some(SaveStatus::ok("New note draft.")));
    }

    pub fn edit_note(&self, note: &notes::Note) {
        self.selected_note_id.set(Some(note.id.clone()));
        self.note_title.set(note.title.clone());
        self.note_content.set(note.content.clone());
        self.note_confirm_delete.set(false);
        self.page.set(Page::Copilot);
        self.copilot_tab.set("notes");
    }

    pub fn save_note(&self) {
        let this = self.clone();
        let id = self.selected_note_id.get().unwrap_or_default();
        let title = self.note_title.get();
        let content = self.note_content.get();
        let archived = self
            .selected_note_id
            .get()
            .and_then(|selected| {
                self.notes.get().and_then(|list| {
                    list.into_iter()
                        .find(|note| note.id == selected)
                        .map(|note| note.archived)
                })
            })
            .unwrap_or(false);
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
                archived,
            };
            match blocking(move || notes::upsert_note(note).map_err(|e| e.to_string())).await {
                Ok(Ok(saved)) => {
                    this.selected_note_id.set(Some(saved.id));
                    this.note_confirm_delete.set(false);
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

    /// Archive or restore the selected note. Archived notes stay in the local
    /// store but are excluded from the copilot note tools.
    pub fn set_note_archived(&self, archived: bool) {
        let Some(id) = self.selected_note_id.get() else {
            self.save_status
                .set(Some(SaveStatus::err("No note selected.")));
            return;
        };
        let this = self.clone();
        self.spawn_app(async move {
            match blocking(move || notes::set_archived(&id, archived).map_err(|e| e.to_string()))
                .await
            {
                Ok(Ok(saved)) => {
                    this.note_title.set(saved.title.clone());
                    this.note_content.set(saved.content.clone());
                    this.note_confirm_delete.set(false);
                    this.save_status.set(Some(SaveStatus::ok(if archived {
                        "Note archived."
                    } else {
                        "Note restored."
                    })));
                    this.refresh();
                }
                Ok(Err(e)) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Archive failed: {e}")))),
                Err(e) => this
                    .save_status
                    .set(Some(SaveStatus::err(format!("Archive task failed: {e}")))),
            }
        });
    }

    /// Ask for confirmation before deleting the selected note. A second call
    /// while the confirmation is active deletes it.
    pub fn delete_note(&self) {
        let id = self.selected_note_id.get().unwrap_or_default();
        if id.is_empty() {
            self.save_status
                .set(Some(SaveStatus::err("No note selected.")));
            return;
        }
        if !self.note_confirm_delete.get() {
            self.note_confirm_delete.set(true);
            self.save_status.set(Some(SaveStatus::err(
                "Press Confirm delete note to delete the selected note (irreversible).",
            )));
            return;
        }
        self.note_confirm_delete.set(false);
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

    pub fn cancel_delete_note(&self) {
        self.note_confirm_delete.set(false);
        self.save_status.set(None);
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
        let sessions_signal = self.chat_sessions;
        let active = self.active_session_id;
        let messages = self.chat_messages;
        let chat_error = self.chat_error;
        self.spawn_app(async move {
            let _guard = CHAT_STORE_LOCK.lock().await;
            match blocking(chat::load_sessions).await {
                Ok(Ok(sessions)) => {
                    // Never activate an archived session: later turns would
                    // be written into it and hidden after restart.
                    let chosen = sessions
                        .iter()
                        .filter(|session| !session.archived)
                        .max_by(|a, b| a.updated_at.cmp(&b.updated_at))
                        .cloned();
                    sessions_signal.set(sessions);
                    match chosen {
                        Some(session) => {
                            active.set(Some(session.id));
                            messages.set(session.messages);
                        }
                        None => {
                            active.set(None);
                            messages.set(Vec::new());
                        }
                    }
                }
                Ok(Err(error)) => chat_error.set(Some(format!(
                    "Saved conversations could not be loaded: {error:#}"
                ))),
                Err(error) => chat_error.set(Some(format!("Chat load task failed: {error}"))),
            }
        });
    }

    /// Persist the chat session store (and optionally the legacy active
    /// transcript) from the latest UI state. Failures are reported through
    /// SaveStatus instead of looking persisted.
    fn persist_chat_session_store(&self, with_history: bool, ok_message: Option<&'static str>) {
        let this = self.clone();
        self.spawn_app(async move {
            let _guard = CHAT_STORE_LOCK.lock().await;
            let sessions = this.chat_sessions.get();
            let history = with_history.then(|| this.chat_messages.get());
            let result =
                blocking(move || chat::persist_sessions(&sessions, history.as_deref())).await;
            match result {
                Ok(Ok(())) => {
                    if let Some(message) = ok_message {
                        this.save_status.set(Some(SaveStatus::ok(message)));
                    }
                }
                Ok(Err(error)) => this.save_status.set(Some(SaveStatus::err(format!(
                    "Conversation save failed: {error:#}"
                )))),
                Err(error) => this.save_status.set(Some(SaveStatus::err(format!(
                    "Conversation save task failed: {error}"
                )))),
            }
        });
    }

    fn ensure_active_chat_session(&self) -> String {
        if let Some(id) = self.active_session_id.get() {
            return id;
        }
        let id = chat::new_session_id();
        let now = chrono::Utc::now().to_rfc3339();
        let session = chat::ChatSession::new(id.clone(), now);
        self.chat_sessions
            .update(|sessions| sessions.insert(0, session));
        self.active_session_id.set(Some(id.clone()));
        self.chat_message_limit.set(30);
        id
    }

    /// Save a completed turn into the session where it started and persist the
    /// session list plus the legacy active transcript.
    fn sync_chat_session(&self, id: &str) {
        let messages = self.chat_messages.get();
        let stored_messages = messages.clone();
        let title = chat::title_for_messages(&messages);
        let now = chrono::Utc::now().to_rfc3339();
        self.chat_sessions.update(|sessions| {
            if let Some(session) = sessions.iter_mut().find(|session| session.id == id) {
                session.messages.clone_from(&stored_messages);
                session.updated_at.clone_from(&now);
                if session.title.trim().is_empty() || session.title == "New chat" {
                    session.title = title;
                }
            }
        });
        self.persist_chat_session_store(true, None);
    }

    pub fn new_chat_session(&self) {
        if self.chat_busy.get() {
            return;
        }
        let id = chat::new_session_id();
        let now = chrono::Utc::now().to_rfc3339();
        let session = chat::ChatSession::new(id.clone(), now);
        self.chat_sessions
            .update(|sessions| sessions.insert(0, session));
        self.active_session_id.set(Some(id));
        self.chat_messages.set(Vec::new());
        self.chat_error.set(None);
        self.chat_confirm_delete.set(None);
        self.chat_message_limit.set(30);
        self.persist_chat_session_store(true, None);
    }

    pub fn select_chat_session(&self, id: &str) {
        if self.chat_busy.get() {
            return;
        }
        let session = self
            .chat_sessions
            .get()
            .into_iter()
            .find(|session| session.id == id);
        if let Some(session) = session {
            self.active_session_id.set(Some(session.id));
            self.chat_messages.set(session.messages);
            self.chat_error.set(None);
            self.chat_confirm_delete.set(None);
            self.chat_message_limit.set(30);
        }
    }

    pub fn archive_chat_session(&self, id: &str) {
        if self.chat_busy.get() {
            return;
        }
        let is_active = self.active_session_id.get().as_deref() == Some(id);
        let mut next_archived = None;
        self.chat_sessions.update(|sessions| {
            if let Some(session) = sessions.iter_mut().find(|session| session.id == id) {
                session.archived = !session.archived;
                session.updated_at = chrono::Utc::now().to_rfc3339();
                next_archived = Some(session.archived);
            }
        });
        self.chat_confirm_delete.set(None);
        let Some(archived) = next_archived else {
            return;
        };
        // An archived session must not stay active: later turns would be
        // written into it and hidden after restart. Move to the newest
        // remaining session, or clear the transcript when none remains.
        let moved = archived && is_active;
        if moved {
            let next = self
                .chat_sessions
                .get()
                .into_iter()
                .filter(|session| !session.archived)
                .max_by(|a, b| a.updated_at.cmp(&b.updated_at));
            match next {
                Some(session) => {
                    self.active_session_id.set(Some(session.id));
                    self.chat_messages.set(session.messages);
                }
                None => {
                    self.active_session_id.set(None);
                    self.chat_messages.set(Vec::new());
                }
            }
            self.chat_message_limit.set(30);
            self.chat_error.set(None);
        }
        self.persist_chat_session_store(
            true,
            Some(if archived {
                "Conversation archived."
            } else {
                "Conversation restored."
            }),
        );
    }

    pub fn delete_chat_session(&self, id: &str) {
        if self.chat_busy.get() {
            return;
        }
        let removed_active = self.active_session_id.get().as_deref() == Some(id);
        self.chat_sessions
            .update(|sessions| sessions.retain(|session| session.id != id));
        self.chat_confirm_delete.set(None);
        if removed_active {
            let next = self
                .chat_sessions
                .get()
                .into_iter()
                .filter(|session| !session.archived)
                .max_by(|a, b| a.updated_at.cmp(&b.updated_at));
            match next {
                Some(session) => {
                    self.active_session_id.set(Some(session.id));
                    self.chat_messages.set(session.messages);
                }
                None => {
                    self.active_session_id.set(None);
                    self.chat_messages.set(Vec::new());
                }
            }
            self.chat_message_limit.set(30);
        }
        self.chat_error.set(None);
        self.persist_chat_session_store(true, Some("Conversation deleted."));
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
        let session_id = self.ensure_active_chat_session();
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
            session_id,
            draft,
            prior_len,
            context,
            snapshot_events,
        ));
    }

    /// Clear the active conversation only; other saved sessions stay intact.
    pub fn clear_chat(&self) {
        if self.chat_busy.get() {
            return;
        }
        self.chat_messages.set(Vec::new());
        self.chat_error.set(None);
        let active_id = self.active_session_id.get();
        if let Some(id) = active_id.as_deref() {
            self.chat_sessions.update(|sessions| {
                if let Some(session) = sessions.iter_mut().find(|session| session.id == id) {
                    session.messages.clear();
                    session.title = "New chat".into();
                    session.updated_at = chrono::Utc::now().to_rfc3339();
                }
            });
        }
        self.persist_chat_session_store(true, None);
    }

    fn set_timeline_day(&self, date: chrono::NaiveDate) {
        self.timeline_day.set(date.format("%Y-%m-%d").to_string());
        self.timeline_list_limit.set(10);
        self.timeline_date_error.set(None);
    }

    pub fn timeline_prev_day(&self) {
        let today = chrono::Local::now().date_naive();
        let current = chrono::NaiveDate::parse_from_str(&self.timeline_day.get(), "%Y-%m-%d")
            .unwrap_or(today);
        if let Some(previous) = current.checked_sub_days(chrono::Days::new(1)) {
            self.set_timeline_day(previous);
        }
    }

    pub fn timeline_next_day(&self) {
        let today = chrono::Local::now().date_naive();
        let current = chrono::NaiveDate::parse_from_str(&self.timeline_day.get(), "%Y-%m-%d")
            .unwrap_or(today);
        if let Some(next) = current.checked_add_days(chrono::Days::new(1)) {
            self.set_timeline_day(next);
        }
    }

    pub fn jump_timeline_date(&self) {
        let raw = self.timeline_jump_date.get();
        let raw = raw.trim();
        match chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
            Ok(date) => {
                self.set_timeline_day(date);
                self.timeline_jump_date.set(String::new());
            }
            Err(_) => self
                .timeline_date_error
                .set(Some("Enter a date as YYYY-MM-DD.".into())),
        }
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
                crate::adapters::private_fs::write_atomic(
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
                    let metadata =
                        crate::adapters::metadata::FileModelMetadata::new(paths.data_dir.clone());
                    let config = if paths.config_path.exists() {
                        crate::adapters::config_store::load(&paths.config_path, &metadata)
                            .map_err(|e| format!("Cannot verify the daemon is stopped: {e}"))?
                    } else {
                        crate::daemon::config::Config::default()
                    };
                    let path = config.event_log_dir_in(&paths.data_dir);
                    // Hold the same exclusive lock the daemon takes before
                    // opening LevelDB across the liveness probe and deletion.
                    // A daemon cannot start in between, and a live daemon or
                    // another deletion makes acquisition fail closed.
                    let _lock = crate::adapters::lock::EventLogLock::try_acquire(&path)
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
        let metadata = crate::adapters::metadata::FileModelMetadata::new(paths.data_dir);
        crate::adapters::config_store::load_or_default(&paths.config_path, &metadata)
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
    session_id: String,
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
    this.sync_chat_session(&session_id);
    this.chat_busy.set(false);
}
