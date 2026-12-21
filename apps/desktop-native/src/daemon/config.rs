//! Configuration shared by the daemon and the native desktop app.
//!
//! `Config` is a single serializable document. The daemon reads `config.json`
//! on startup and the GUI edits the same file, then asks the daemon to reload
//! via `hyprrecal-daemon reload-config` (or SIGUSR2). Every field is exposed
//! through the generated schema so the GUI can render controls from one place.

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub const CONFIG_VERSION: u32 = 1;
pub const DEFAULT_CAPTURE_INTERVAL_SECS: u64 = 90;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    pub daemon: DaemonConfig,
    pub capture: CaptureConfig,
    pub privacy: PrivacyConfig,
    pub diff: DiffConfig,
    pub ocr: OcrConfig,
    pub embeddings: EmbeddingsConfig,
    pub vector_store: VectorStoreConfig,
    pub database: DatabaseConfig,
    pub llm: LlmConfig,
    pub project_tracking: ProjectTrackingConfig,
    pub summaries: SummaryConfig,
    pub memory: MemoryConfig,
    pub capture_descriptions: CaptureDescriptionsConfig,
    pub chat: ChatConfig,
    pub mcp: McpConfig,
    pub web_search: WebSearchConfig,
    pub gui_settings: GuiSettings,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            daemon: DaemonConfig::default(),
            capture: CaptureConfig::default(),
            privacy: PrivacyConfig::default(),
            diff: DiffConfig::default(),
            ocr: OcrConfig::default(),
            embeddings: EmbeddingsConfig::default(),
            vector_store: VectorStoreConfig::default(),
            database: DatabaseConfig::default(),
            llm: LlmConfig::default(),
            project_tracking: ProjectTrackingConfig::default(),
            summaries: SummaryConfig::default(),
            memory: MemoryConfig::default(),
            capture_descriptions: CaptureDescriptionsConfig::default(),
            chat: ChatConfig::default(),
            mcp: McpConfig::default(),
            web_search: WebSearchConfig::default(),
            gui_settings: GuiSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    pub instance: String,
    pub sock_path: Option<PathBuf>,
    pub log_json: bool,
    pub log_level: String,
    pub db_path: Option<PathBuf>,
    pub shutdown_timeout_ms: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            instance: String::new(),
            sock_path: None,
            db_path: None,
            log_json: false,
            log_level: "info".to_string(),
            shutdown_timeout_ms: 2_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureConfig {
    /// Trigger mode: `interval` (time-based) or `smart` (event-driven with
    /// cooldown and heartbeat).
    pub mode: String,
    /// Seconds between screenshots in interval mode. Default 90.
    pub interval_secs: u64,
    /// How long to wait for the screenshot backend.
    pub timeout_ms: u64,
    /// External program used to grab the screen, e.g. `grim -t png -o`.
    pub screenshot_command: String,
    /// Capture only the focused window when the compositor reports geometry
    /// and the screenshot command supports it (grim `-g`).
    pub capture_focused_window: bool,
    /// Whether to evaluate skip rules before capture.
    pub enforce_skip_list: bool,
    /// Minimum delay in seconds between captures after an idle frame.
    pub idle_debounce_secs: u64,
    /// Minimum seconds between captures in smart mode.
    pub smart_min_interval_secs: u64,
    /// Maximum seconds without a capture in smart mode.
    pub smart_max_interval_secs: u64,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            mode: "interval".to_string(),
            interval_secs: DEFAULT_CAPTURE_INTERVAL_SECS,
            timeout_ms: 5_000,
            screenshot_command: "grim -t png -".to_string(),
            capture_focused_window: false,
            enforce_skip_list: true,
            idle_debounce_secs: 0,
            smart_min_interval_secs: 15,
            smart_max_interval_secs: 180,
        }
    }
}

impl CaptureConfig {
    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.interval_secs.max(1))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrivacyConfig {
    /// Mode: off, hash_only, cropped_diff, full_frame.
    pub retention_mode: String,
    /// Fail closed: skip capture when the focused window cannot be determined,
    /// because skip rules cannot be evaluated without class/title/workspace.
    /// Set to false only to explicitly allow capture on other compositors.
    pub require_focus: bool,
    /// Skip built-in video/game/private window categories.
    pub use_builtin_skip_rules: bool,
    pub skip_fullscreen: bool,
    pub skip_title_patterns: Vec<String>,
    pub skip_class_patterns: Vec<String>,
    pub extra_skip_rules: Vec<SkipRule>,
    pub allow_rules: Vec<SkipRule>,
    /// Days to retain local event records and stored artifacts.
    pub retention_days: u32,
    /// Hours to retain cropped diff images before deletion.
    pub crop_ttl_hours: u32,
    pub max_cropped_regions: usize,
    pub max_cropped_bytes: usize,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self {
            retention_mode: "cropped_diff".to_string(),
            require_focus: true,
            use_builtin_skip_rules: true,
            skip_fullscreen: true,
            skip_title_patterns: Vec::new(),
            skip_class_patterns: Vec::new(),
            extra_skip_rules: Vec::new(),
            allow_rules: Vec::new(),
            retention_days: 30,
            crop_ttl_hours: 3,
            max_cropped_regions: 16,
            max_cropped_bytes: 8 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SkipRule {
    pub id: String,
    pub class_regex: Option<String>,
    pub title_regex: Option<String>,
    pub workspace: Option<i64>,
    pub skip_capture: bool,
    pub skip_ocr: bool,
    pub skip_embedding: bool,
    pub skip_llm: bool,
    pub reason: String,
}

impl Default for SkipRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            class_regex: None,
            title_regex: None,
            workspace: None,
            skip_capture: true,
            skip_ocr: true,
            skip_embedding: true,
            skip_llm: true,
            reason: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiffConfig {
    /// xor or absdiff.
    pub algorithm: String,
    /// 0-255 threshold below which a pixel counts as unchanged.
    pub pixel_threshold: u8,
    /// Ignore connected components smaller than this many pixels.
    pub min_component_pixels: usize,
    /// Expand merged component regions by this many pixels.
    pub region_padding: u32,
    /// Ratio of changed pixels below which the frame is idle.
    pub idle_changed_ratio: f32,
    /// Convert to grayscale before comparison.
    pub grayscale: bool,
}

impl Default for DiffConfig {
    fn default() -> Self {
        Self {
            algorithm: "absdiff".to_string(),
            pixel_threshold: 12,
            min_component_pixels: 24,
            region_padding: 8,
            idle_changed_ratio: 0.0005,
            grayscale: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OcrConfig {
    pub enabled: bool,
    /// `local` (built-in ONNX models), a built-in provider id, or `http`
    /// (remote endpoint).
    pub provider: String,
    /// Local model id from `daemon::models` (ignored for remote providers).
    pub model_id: String,
    /// Intra-op threads for the local ONNX sessions (ignored for http).
    pub threads: usize,
    pub endpoint: String,
    /// Env var holding the API key; value is never stored in config.
    pub api_key_env: String,
    pub model: String,
    pub language: String,
    pub timeout_ms: u64,
    pub max_retries: u32,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "local".to_string(),
            model_id: crate::daemon::models::DEFAULT_OCR_MODEL.to_string(),
            threads: 2,
            endpoint: String::new(),
            api_key_env: "HYPRRECAL_OCR_API_KEY".to_string(),
            model: "default".to_string(),
            language: "eng".to_string(),
            timeout_ms: 10_000,
            max_retries: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmbeddingsConfig {
    pub enabled: bool,
    /// `local` (built-in ONNX models), a built-in provider id, or `http`
    /// (remote endpoint).
    pub provider: String,
    /// Local model id from `daemon::models` (ignored for remote providers).
    pub model_id: String,
    /// Intra-op threads for the local ONNX session (ignored for http).
    pub threads: usize,
    pub endpoint: String,
    pub api_key_env: String,
    pub model: String,
    pub dimensions: usize,
    pub timeout_ms: u64,
    pub max_retries: u32,
}

impl Default for EmbeddingsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "local".to_string(),
            model_id: crate::daemon::models::DEFAULT_EMBEDDING_MODEL.to_string(),
            threads: 2,
            endpoint: String::new(),
            api_key_env: "HYPRRECAL_EMBEDDING_API_KEY".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            timeout_ms: 15_000,
            max_retries: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VectorStoreConfig {
    pub enabled: bool,
    /// `local` (JSONL under the data directory) or `http` (cloud endpoint).
    pub adapter: String,
    pub endpoint: String,
    pub api_key_env: String,
    pub collection: String,
    pub timeout_ms: u64,
    pub max_retries: u32,
}

impl Default for VectorStoreConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            adapter: "local".to_string(),
            endpoint: String::new(),
            api_key_env: "HYPRRECAL_VECTOR_API_KEY".to_string(),
            collection: "hyprrecal".to_string(),
            timeout_ms: 15_000,
            max_retries: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DatabaseConfig {
    /// PostgreSQL URI. Env override: DATABASE_URL / HYPRRECAL_DATABASE_URL.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub uri: String,
    pub uri_env: String,
    pub schema: String,
    pub pool_size: u32,
    pub connect_timeout_ms: u64,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            uri: String::new(),
            uri_env: "DATABASE_URL".to_string(),
            schema: "public".to_string(),
            pool_size: 4,
            connect_timeout_ms: 5_000,
        }
    }
}

impl DatabaseConfig {
    /// Configured URI (the `uri` field). Environment resolution moved to the
    /// composition root: the daemon resolves `uri_env` through the
    /// `SecretSource` port and passes the winning value into adapters. Never
    /// log this value.
    pub fn configured_uri(&self) -> Option<String> {
        if self.uri.is_empty() {
            None
        } else {
            Some(self.uri.clone())
        }
    }

    /// Resolve the connection URI. The secret named by `uri_env` is an
    /// override; the configured `uri` is the fallback when the variable is
    /// unset or empty. Never log the result.
    pub fn resolved_uri(&self, secrets: &dyn crate::daemon::ports::SecretSource) -> Option<String> {
        if self.uri_env.is_empty() {
            return self.configured_uri();
        }
        secrets
            .get(&self.uri_env)
            .filter(|uri| !uri.is_empty())
            .or_else(|| self.configured_uri())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    /// Built-in provider id, or `http` for a custom OpenAI-compatible URL.
    pub provider: String,
    pub endpoint: String,
    pub api_key_env: String,
    pub model: String,
    pub timeout_ms: u64,
    pub max_retries: u32,
    pub max_tokens: u32,
    pub temperature: f32,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            provider: "http".to_string(),
            endpoint: String::new(),
            api_key_env: "HYPRRECAL_LLM_API_KEY".to_string(),
            model: "gpt-4o-mini".to_string(),
            timeout_ms: 60_000,
            max_retries: 2,
            max_tokens: 2048,
            temperature: 0.2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectTrackingConfig {
    pub enabled: bool,
    /// Minimum confidence to accept an inferred project.
    pub threshold: f32,
    pub ai_enabled: bool,
    pub inference_interval_secs: u64,
    pub predefined_rules: Vec<ProjectRule>,
}

impl Default for ProjectTrackingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: 0.72,
            ai_enabled: false,
            inference_interval_secs: 300,
            predefined_rules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct ProjectRule {
    pub name: String,
    pub class_regex: Option<String>,
    pub title_regex: Option<String>,
    pub workspace: Option<i64>,
    pub priority: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SummaryConfig {
    pub hourly_enabled: bool,
    pub daily_enabled: bool,
    pub weekly_enabled: bool,
    pub hourly_cron: String,
    pub daily_cron: String,
    pub weekly_cron: String,
    pub timezone_offset_minutes: i32,
    pub include_ocr_text: bool,
    pub include_diff_regions: bool,
    /// Allow summary jobs to delete stored originals in `curated` mode.
    pub curation_enabled: bool,
    /// Maximum capture runs sent in one summary prompt.
    pub max_runs: usize,
    /// Maximum characters of capture context sent in one summary prompt.
    pub max_context_chars: usize,
}

impl Default for SummaryConfig {
    fn default() -> Self {
        Self {
            hourly_enabled: false,
            daily_enabled: false,
            weekly_enabled: false,
            hourly_cron: "0 * * * *".to_string(),
            daily_cron: "0 0 * * *".to_string(),
            weekly_cron: "0 0 * * 0".to_string(),
            timezone_offset_minutes: 0,
            include_ocr_text: true,
            include_diff_regions: false,
            curation_enabled: true,
            max_runs: 120,
            max_context_chars: 16_000,
        }
    }
}

/// Advisory pattern detection over recent summaries and captures. The job
/// only writes `memory_insight` events; it never changes config or projects.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryConfig {
    pub enabled: bool,
    pub interval_secs: u64,
    pub lookback_days: u32,
    pub min_runs: usize,
    pub min_confidence: f32,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_secs: 3_600,
            lookback_days: 7,
            min_runs: 10,
            min_confidence: 0.6,
        }
    }
}

/// AI captions for recent capture runs, shown in the timeline's sidebar and
/// editable there. Off until the LLM endpoint is configured.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureDescriptionsConfig {
    pub enabled: bool,
    /// Seconds between captioning batches.
    pub interval_secs: u64,
    /// How many runs one LLM call captions.
    pub batch_size: usize,
    /// Only runs this recent are captioned.
    pub lookback_hours: u32,
}

impl Default for CaptureDescriptionsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_secs: 900,
            batch_size: 8,
            lookback_hours: 24,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChatConfig {
    pub enabled: bool,
    pub top_k: usize,
    pub max_context_chars: usize,
    pub cite_evidence: bool,
    pub allowed_tools: Vec<String>,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            top_k: 8,
            max_context_chars: 24_000,
            cite_evidence: true,
            allowed_tools: vec![
                "vector_query".to_string(),
                "read_note".to_string(),
                "update_note".to_string(),
                "search_captures".to_string(),
                "get_capture".to_string(),
                "list_summaries".to_string(),
                "list_projects".to_string(),
                "memory_insights".to_string(),
                "web_search".to_string(),
            ],
        }
    }
}

/// Whether one tool name is allowed by a `chat.allowed_tools` entry list.
/// Entries are exact names or trailing wildcards (`"read_*"` covers
/// `read_note`). A bare `"*"` has an empty prefix and is not a wildcard; an
/// empty list allows nothing. The caller trims the stored entry, so a
/// whitespace-padded entry still matches.
pub fn tool_allowed(name: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|entry| {
        let entry = entry.trim();
        entry == name
            || entry
                .strip_suffix('*')
                .is_some_and(|prefix| !prefix.is_empty() && name.starts_with(prefix))
    })
}

/// Explicit web search for the chat copilot. Disabled by default; when
/// enabled the tool sends only the sanitized query text to the configured
/// provider and never forwards local capture content. API keys come from
/// `api_key_env`, never from config.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebSearchConfig {
    pub enabled: bool,
    /// `brave`, `tavily`, or `custom` (JSON POST endpoint).
    pub provider: String,
    /// Override endpoint. Empty uses the provider default (not for custom).
    pub endpoint: String,
    pub api_key_env: String,
    pub timeout_ms: u64,
    pub max_results: usize,
}

impl Default for WebSearchConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "brave".to_string(),
            endpoint: String::new(),
            api_key_env: "HYPRRECAL_WEB_SEARCH_API_KEY".to_string(),
            timeout_ms: 15_000,
            max_results: 5,
        }
    }
}

impl WebSearchConfig {
    /// Effective endpoint for the configured provider, or an empty string
    /// when a custom provider has no endpoint configured.
    pub fn resolved_endpoint(&self) -> &str {
        let trimmed = self.endpoint.trim();
        if !trimmed.is_empty() {
            return trimmed;
        }
        match self.provider.as_str() {
            "brave" => "https://api.search.brave.com/res/v1/web/search",
            "tavily" => "https://api.tavily.com/search",
            _ => "",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    pub enabled: bool,
    pub allow_https_only: bool,
    pub timeout_ms: u64,
    pub servers: Vec<McpServer>,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            allow_https_only: true,
            timeout_ms: 15_000,
            servers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct McpServer {
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub api_key_env: String,
}

/// Values rendered by the native settings page. Keeping them inside `Config`
/// means there is one file to read and write, not two schemas.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GuiSettings {
    pub theme: String,
    pub accent: String,
    pub language: String,
    pub start_on_login: bool,
    pub minimize_to_tray: bool,
    pub show_tray_icon: bool,
    pub notifications: bool,
    pub compact_timeline: bool,
    pub timeline_days: u32,
    pub chart_animations: bool,
    pub default_workspace_filter: String,
    pub capture_interval_quick_presets: Vec<u64>,
    pub dashboard_refresh_secs: u64,
}

impl Default for GuiSettings {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            accent: "hyprland".to_string(),
            language: "en".to_string(),
            start_on_login: false,
            minimize_to_tray: true,
            show_tray_icon: true,
            notifications: true,
            compact_timeline: false,
            timeline_days: 7,
            chart_animations: false,
            default_workspace_filter: "all".to_string(),
            capture_interval_quick_presets: vec![30, 60, 90, 300],
            dashboard_refresh_secs: 5,
        }
    }
}

/// Configs from before the provider field used the HTTP endpoint whenever one
/// was configured. Keep that behavior instead of switching them to local.
pub(crate) fn preserve_legacy_providers(root: &mut serde_json::Value) {
    let Some(object) = root.as_object_mut() else {
        return;
    };
    for section in ["ocr", "embeddings"] {
        let Some(section_value) = object.get_mut(section) else {
            continue;
        };
        let Some(section_object) = section_value.as_object_mut() else {
            continue;
        };
        if section_object.contains_key("provider") {
            continue;
        }
        let has_endpoint = section_object
            .get("endpoint")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|endpoint| !endpoint.trim().is_empty());
        if has_endpoint {
            section_object.insert(
                "provider".to_string(),
                serde_json::Value::String("http".to_string()),
            );
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let mut value: serde_json::Value = serde_json::from_str(&raw)
            .with_context(|| format!("parsing config {}", path.display()))?;
        preserve_legacy_providers(&mut value);
        let mut cfg: Self = serde_json::from_value(value)
            .with_context(|| format!("parsing config {}", path.display()))?;
        cfg.normalize_providers();
        cfg.normalize_local_model_ids();
        cfg.validate()?;
        Ok(cfg)
    }

    /// Canonicalize provider ids: `custom` is an alias for `http`, and empty
    /// or whitespace ids fall back to the section default.
    pub(crate) fn normalize_providers(&mut self) {
        for (provider, fallback) in [
            (&mut self.ocr.provider, "local"),
            (&mut self.embeddings.provider, "local"),
            (&mut self.llm.provider, "http"),
        ] {
            let trimmed = provider.trim();
            *provider = match trimmed {
                "" => fallback.to_string(),
                "custom" => "http".to_string(),
                other => other.to_string(),
            };
        }
    }

    /// An empty local model id means the catalog default, matching the
    /// Settings UI's placeholder and notice. Normalize it before validation
    /// so the saved config and the running daemon agree.
    pub(crate) fn normalize_local_model_ids(&mut self) {
        if self.ocr.provider == "local" && self.ocr.model_id.trim().is_empty() {
            self.ocr.model_id = crate::daemon::models::DEFAULT_OCR_MODEL.to_string();
        }
        if self.embeddings.provider == "local" && self.embeddings.model_id.trim().is_empty() {
            self.embeddings.model_id = crate::daemon::models::DEFAULT_EMBEDDING_MODEL.to_string();
        }
    }

    pub fn load_or_default(path: &Path) -> Result<Self> {
        if path.exists() {
            return Self::load(path);
        }
        let cfg = Self::default();
        cfg.save(path)?;
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut json = serde_json::to_string_pretty(self)?;
        json.push('\n');
        fs::write(path, json)?;
        Ok(())
    }

    pub fn json_schema() -> Result<String> {
        // Manual schema would drift; keep a small generated description for the GUI.
        let template = serde_json::json!({
            "title": "HyprRecalConfig",
            "type": "object",
            "version": CONFIG_VERSION,
            "sections": ["daemon", "capture", "privacy", "diff", "ocr", "embeddings",
                         "vector_store", "database", "llm", "project_tracking",
                         "summaries", "memory", "capture_descriptions", "chat", "mcp",
                         "web_search", "gui_settings"],
            "gui_settings_fields": GuiSettings::field_metadata(),
        });
        Ok(serde_json::to_string_pretty(&template)?)
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_capture_privacy()?;
        self.validate_jobs()?;
        self.validate_web_and_mcp()?;
        self.compile_skip_patterns()?;
        Ok(())
    }

    fn validate_capture_privacy(&self) -> Result<()> {
        if self.version != CONFIG_VERSION {
            bail!(
                "unsupported config version {} (expected {})",
                self.version,
                CONFIG_VERSION
            );
        }
        if self.capture.interval_secs == 0 {
            bail!("capture.interval_secs must be >= 1");
        }
        if !matches!(self.capture.mode.as_str(), "interval" | "smart") {
            bail!("capture.mode must be 'interval' or 'smart'");
        }
        if self.capture.smart_min_interval_secs == 0 {
            bail!("capture.smart_min_interval_secs must be >= 1");
        }
        if self.capture.smart_max_interval_secs < self.capture.smart_min_interval_secs {
            bail!("capture.smart_max_interval_secs must be >= capture.smart_min_interval_secs");
        }
        if self.capture.screenshot_command.trim().is_empty() {
            bail!("capture.screenshot_command must not be empty");
        }
        if self.privacy.retention_days == 0 {
            bail!("privacy.retention_days must be >= 1");
        }
        if self.privacy.crop_ttl_hours == 0 {
            bail!("privacy.crop_ttl_hours must be >= 1");
        }
        if !matches!(self.diff.algorithm.as_str(), "xor" | "absdiff") {
            bail!("diff.algorithm must be 'xor' or 'absdiff'");
        }
        if !matches!(
            self.privacy.retention_mode.as_str(),
            "off" | "hash_only" | "cropped_diff" | "full_frame" | "curated"
        ) {
            bail!("invalid privacy.retention_mode");
        }
        if !matches!(self.vector_store.adapter.as_str(), "local" | "http") {
            bail!("vector_store.adapter must be 'local' or 'http'");
        }
        if self.vector_store.collection.trim().is_empty() {
            bail!("vector_store.collection must not be empty");
        }
        if self.vector_store.enabled && self.vector_store.adapter == "http" {
            let endpoint = self.vector_store.endpoint.trim();
            if endpoint.is_empty() {
                bail!("vector_store.endpoint must be set for the http adapter");
            }
            if !endpoint.starts_with("https://")
                && !endpoint.starts_with("http://localhost")
                && !endpoint.starts_with("http://127.0.0.1")
                && !endpoint.starts_with("http://[::1]")
            {
                bail!("vector_store.endpoint must use https (http is allowed only for localhost)");
            }
        }
        self.validate_local_models()
    }

    /// Provider and local-model validation for OCR/embeddings. Only used ids
    /// must exist in the catalog with the section's model kind, so an entry
    /// can be pre-configured before its model is downloaded.
    fn validate_local_models(&self) -> Result<()> {
        use crate::daemon::models::ModelKind;
        use crate::daemon::providers::{Category, is_valid_provider};
        for (section, kind, provider, model_id, threads) in [
            (
                "ocr",
                ModelKind::Ocr,
                self.ocr.provider.as_str(),
                self.ocr.model_id.as_str(),
                self.ocr.threads,
            ),
            (
                "embeddings",
                ModelKind::Embeddings,
                self.embeddings.provider.as_str(),
                self.embeddings.model_id.as_str(),
                self.embeddings.threads,
            ),
        ] {
            let category = if section == "ocr" {
                Category::Ocr
            } else {
                Category::Embeddings
            };
            if !is_valid_provider(category, provider) {
                bail!(
                    "{section}.provider must be 'local', 'http', 'custom', or a built-in provider id"
                );
            }
            if provider == "local" && threads == 0 {
                bail!("{section}.threads must be >= 1");
            }
            if provider == "local" {
                let Some(entry) = crate::daemon::models::entry(model_id) else {
                    bail!("{section}.model_id '{model_id}' is not in the model catalog");
                };
                if entry.kind != kind {
                    let expected = match kind {
                        ModelKind::Ocr => "an OCR model",
                        ModelKind::Embeddings => "an embeddings model",
                        ModelKind::Runtime => "the runtime",
                    };
                    bail!("{section}.model_id '{model_id}' is not {expected}");
                }
            }
        }
        if !is_valid_provider(Category::Llm, &self.llm.provider) {
            bail!("llm.provider must be 'http', 'custom', or a built-in provider id");
        }
        Ok(())
    }

    fn validate_jobs(&self) -> Result<()> {
        crate::daemon::cron::CronSchedule::parse(&self.summaries.hourly_cron)
            .context("summaries.hourly_cron")?;
        crate::daemon::cron::CronSchedule::parse(&self.summaries.daily_cron)
            .context("summaries.daily_cron")?;
        crate::daemon::cron::CronSchedule::parse(&self.summaries.weekly_cron)
            .context("summaries.weekly_cron")?;
        if self.summaries.max_runs == 0 {
            bail!("summaries.max_runs must be >= 1");
        }
        if self.summaries.max_context_chars < 500 {
            bail!("summaries.max_context_chars must be >= 500");
        }
        if self.memory.interval_secs == 0 {
            bail!("memory.interval_secs must be >= 1");
        }
        if self.memory.lookback_days == 0 {
            bail!("memory.lookback_days must be >= 1");
        }
        if !(0.0..=1.0).contains(&self.memory.min_confidence) {
            bail!("memory.min_confidence must be between 0 and 1");
        }
        if !(0.0..=1.0).contains(&self.project_tracking.threshold) {
            bail!("project_tracking.threshold must be between 0 and 1");
        }
        if self.diff.idle_changed_ratio < 0.0 {
            bail!("diff.idle_changed_ratio must be >= 0");
        }
        if self.capture_descriptions.batch_size == 0 {
            bail!("capture_descriptions.batch_size must be >= 1");
        }
        if self.capture_descriptions.interval_secs == 0 {
            bail!("capture_descriptions.interval_secs must be >= 1");
        }
        Ok(())
    }

    fn validate_web_and_mcp(&self) -> Result<()> {
        if !matches!(
            self.web_search.provider.as_str(),
            "brave" | "tavily" | "custom"
        ) {
            bail!("web_search.provider must be 'brave', 'tavily' or 'custom'");
        }
        if self.web_search.max_results == 0 || self.web_search.max_results > 10 {
            bail!("web_search.max_results must be between 1 and 10");
        }
        if self.web_search.enabled {
            let endpoint = self.web_search.resolved_endpoint();
            if endpoint.is_empty() {
                bail!("web_search.endpoint must be set for the custom provider");
            }
            if !endpoint.starts_with("https://")
                && !endpoint.starts_with("http://localhost")
                && !endpoint.starts_with("http://127.0.0.1")
                && !endpoint.starts_with("http://[::1]")
            {
                bail!("web_search endpoint must use https (http is allowed only for localhost)");
            }
        }
        if self.mcp.enabled && self.mcp.allow_https_only {
            for server in &self.mcp.servers {
                if server.enabled && !server.url.starts_with("https://") {
                    bail!("MCP server '{}' must use https", server.name);
                }
            }
        }
        Ok(())
    }

    /// Precompile every skip rule and skip pattern once. Validation uses the
    /// same pass so the capture loop never pays regex parse cost.
    pub fn compile_skip_patterns(&self) -> Result<CompiledSkipPatterns> {
        let mut rules = Vec::new();
        for (group, extra_rules) in [
            ("extra", self.privacy.extra_skip_rules.as_slice()),
            ("allow", self.privacy.allow_rules.as_slice()),
        ] {
            for rule in extra_rules {
                let class = rule
                    .class_regex
                    .as_ref()
                    .map(|p| Regex::new(p))
                    .transpose()
                    .with_context(|| format!("invalid class regex in rule {}", rule.id))?;
                let title = rule
                    .title_regex
                    .as_ref()
                    .map(|p| Regex::new(p))
                    .transpose()
                    .with_context(|| format!("invalid title regex in rule {}", rule.id))?;
                rules.push(CompiledRule {
                    group: group.to_string(),
                    id: rule.id.clone(),
                    class,
                    title,
                    workspace: rule.workspace,
                    skip_capture: rule.skip_capture,
                    skip_ocr: rule.skip_ocr,
                    skip_embedding: rule.skip_embedding,
                    skip_llm: rule.skip_llm,
                    reason: rule.reason.clone(),
                });
            }
        }
        let title_patterns = self
            .privacy
            .skip_title_patterns
            .iter()
            .map(|pattern| {
                Regex::new(pattern)
                    .with_context(|| format!("invalid skip_title_pattern '{pattern}'"))
            })
            .collect::<Result<Vec<_>>>()?;
        let class_patterns = self
            .privacy
            .skip_class_patterns
            .iter()
            .map(|pattern| {
                Regex::new(pattern)
                    .with_context(|| format!("invalid skip_class_pattern '{pattern}'"))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(CompiledSkipPatterns {
            rules,
            title_patterns,
            class_patterns,
        })
    }

    /// LevelDB directory for this config: explicit `daemon.db_path` or the
    /// resolved data directory's default `leveldb` folder. The resolved data
    /// directory comes from the composition root (`Paths`), not the
    /// environment.
    pub fn event_log_dir_in(&self, data_dir: &Path) -> PathBuf {
        resolve_path(self.daemon.db_path.as_deref(), data_dir, "leveldb")
    }
}

/// Resolve one daemon path: an explicit config override wins over the default
/// name under the composition root's resolved data directory.
pub fn resolve_path(override_path: Option<&Path>, data_dir: &Path, default: &str) -> PathBuf {
    override_path.map_or_else(|| data_dir.join(default), Path::to_path_buf)
}

#[derive(Debug, Clone)]
pub struct CompiledRule {
    pub group: String,
    pub id: String,
    pub class: Option<Regex>,
    pub title: Option<Regex>,
    pub workspace: Option<i64>,
    pub skip_capture: bool,
    pub skip_ocr: bool,
    pub skip_embedding: bool,
    pub skip_llm: bool,
    pub reason: String,
}

/// Every precompiled skip rule and skip pattern for one config snapshot.
#[derive(Debug, Clone)]
pub struct CompiledSkipPatterns {
    pub rules: Vec<CompiledRule>,
    pub title_patterns: Vec<Regex>,
    pub class_patterns: Vec<Regex>,
}

impl GuiSettings {
    /// Field descriptions consumed by the native settings page.
    pub fn field_metadata() -> Vec<serde_json::Value> {
        vec![
            serde_json::json!({"key":"theme","type":"select","options":["system","dark","light"],"label":"Theme"}),
            serde_json::json!({"key":"accent","type":"select","options":["hyprland","blue","green","rose"],"label":"Accent"}),
            serde_json::json!({"key":"language","type":"select","options":["en"],"label":"Language"}),
            serde_json::json!({"key":"start_on_login","type":"switch","label":"Start on login"}),
            serde_json::json!({"key":"minimize_to_tray","type":"switch","label":"Minimize to tray"}),
            serde_json::json!({"key":"show_tray_icon","type":"switch","label":"Show tray icon"}),
            serde_json::json!({"key":"notifications","type":"switch","label":"Notifications"}),
            serde_json::json!({"key":"compact_timeline","type":"switch","label":"Compact timeline"}),
            serde_json::json!({"key":"timeline_days","type":"number","min":1,"max":365,"label":"Timeline days"}),
            serde_json::json!({"key":"chart_animations","type":"switch","label":"Chart animations"}),
            serde_json::json!({"key":"default_workspace_filter","type":"text","label":"Default workspace filter"}),
            serde_json::json!({"key":"capture_interval_quick_presets","type":"number[]","label":"Capture interval presets"}),
            serde_json::json!({"key":"dashboard_refresh_secs","type":"number","min":1,"max":300,"label":"Dashboard refresh (s)"}),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::ports::SecretSource;
    use std::collections::HashMap;

    struct Secrets(HashMap<String, String>);

    impl SecretSource for Secrets {
        fn get(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    fn db(uri: &str, uri_env: &str) -> DatabaseConfig {
        DatabaseConfig {
            uri: uri.to_string(),
            uri_env: uri_env.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn database_uri_prefers_the_environment_override() {
        let secrets = Secrets(HashMap::from([(
            "DATABASE_URL".to_string(),
            "postgresql://env/db".to_string(),
        )]));
        assert_eq!(
            db("postgresql://cfg/db", "DATABASE_URL").resolved_uri(&secrets),
            Some("postgresql://env/db".to_string())
        );
    }

    #[test]
    fn database_uri_falls_back_to_the_configured_value() {
        // The variable name is set in the config but absent from the
        // environment: the configured URI must still be used.
        let secrets = Secrets(HashMap::new());
        assert_eq!(
            db("postgresql://cfg/db", "DATABASE_URL").resolved_uri(&secrets),
            Some("postgresql://cfg/db".to_string())
        );
        // An empty override is not a URI either.
        let empty = Secrets(HashMap::from([("DATABASE_URL".to_string(), String::new())]));
        assert_eq!(
            db("postgresql://cfg/db", "DATABASE_URL").resolved_uri(&empty),
            Some("postgresql://cfg/db".to_string())
        );
        assert_eq!(db("", "DATABASE_URL").resolved_uri(&secrets), None);
    }

    #[test]
    fn local_model_ids_must_match_the_section_kind() {
        let mut cfg = Config::default();
        cfg.ocr.provider = "local".to_string();
        cfg.ocr.model_id = crate::daemon::models::DEFAULT_EMBEDDING_MODEL.to_string();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("ocr.model_id"), "{err}");
        assert!(err.contains("an OCR model"), "{err}");

        cfg.ocr.model_id = crate::daemon::models::DEFAULT_OCR_MODEL.to_string();
        cfg.embeddings.provider = "local".to_string();
        cfg.embeddings.model_id = crate::daemon::models::DEFAULT_OCR_MODEL.to_string();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("embeddings.model_id"), "{err}");
        assert!(err.contains("an embeddings model"), "{err}");

        cfg.embeddings.model_id = crate::daemon::models::DEFAULT_EMBEDDING_MODEL.to_string();
        assert!(cfg.validate().is_ok());

        // Local threads must be >= 1, but the http provider ignores them.
        cfg.ocr.provider = "local".to_string();
        cfg.ocr.threads = 0;
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("ocr.threads"), "{err}");
        cfg.ocr.provider = "http".to_string();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn empty_local_model_ids_normalize_to_the_catalog_defaults() {
        let mut cfg = Config::default();
        cfg.ocr.model_id.clear();
        cfg.embeddings.model_id.clear();
        cfg.normalize_local_model_ids();
        assert_eq!(cfg.ocr.model_id, crate::daemon::models::DEFAULT_OCR_MODEL);
        assert_eq!(
            cfg.embeddings.model_id,
            crate::daemon::models::DEFAULT_EMBEDDING_MODEL
        );
        assert!(cfg.validate().is_ok());

        // The HTTP provider ignores model_id, so an empty value stays empty.
        cfg.ocr.provider = "http".to_string();
        cfg.ocr.model_id.clear();
        cfg.normalize_local_model_ids();
        assert!(cfg.ocr.model_id.is_empty());
    }

    #[test]
    fn builtin_provider_ids_validate_and_normalize() {
        let mut cfg = Config::default();
        assert_eq!(cfg.llm.provider, "http");
        cfg.llm.provider = "openai".to_string();
        cfg.ocr.provider = "mistral".to_string();
        cfg.embeddings.provider = "cohere".to_string();
        assert!(cfg.validate().is_ok());

        cfg.llm.provider = "not-a-provider".to_string();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("llm.provider"), "{err}");

        cfg.llm.provider = "custom".to_string();
        cfg.ocr.provider = "custom".to_string();
        cfg.embeddings.provider = " ".to_string();
        cfg.normalize_providers();
        assert_eq!(cfg.llm.provider, "http");
        assert_eq!(cfg.ocr.provider, "http");
        assert_eq!(cfg.embeddings.provider, "local");
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn legacy_configs_with_endpoints_keep_the_http_provider() {
        let mut value = serde_json::json!({
            "ocr": { "enabled": true, "endpoint": "https://ocr.example" },
            "embeddings": { "enabled": true, "endpoint": "  " }
        });
        preserve_legacy_providers(&mut value);
        assert_eq!(value["ocr"]["provider"], "http");
        assert!(value["embeddings"].get("provider").is_none());

        let mut explicit = serde_json::json!({
            "ocr": { "provider": "local", "endpoint": "https://ocr.example" }
        });
        preserve_legacy_providers(&mut explicit);
        assert_eq!(explicit["ocr"]["provider"], "local");
    }
}
