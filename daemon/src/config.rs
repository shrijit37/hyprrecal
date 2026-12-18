//! Configuration shared by the daemon and the native desktop app.
//!
//! `Config` is a single serializable document. The daemon reads `config.json`
//! on startup and the GUI edits the same file, then asks the daemon to reload
//! via `hyprrecal-daemon reload-config` (or SIGUSR2). Every field is exposed
//! through the generated schema so the GUI can render controls from one place.

use anyhow::{Context, Result, bail};
use chrono::Utc;
use directories::ProjectDirs;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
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
    pub capture_descriptions: CaptureDescriptionsConfig,
    pub chat: ChatConfig,
    pub mcp: McpConfig,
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
            capture_descriptions: CaptureDescriptionsConfig::default(),
            chat: ChatConfig::default(),
            mcp: McpConfig::default(),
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
            instance: env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default(),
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
    /// Seconds between screenshots. Default 90.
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
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            interval_secs: DEFAULT_CAPTURE_INTERVAL_SECS,
            timeout_ms: 5_000,
            screenshot_command: "grim -t png -".to_string(),
            capture_focused_window: false,
            enforce_skip_list: true,
            idle_debounce_secs: 0,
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
    /// Days to retain local event records and crop artifact directories.
    pub retention_days: u32,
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
            enabled: false,
            adapter: "http".to_string(),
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
    /// Resolved URI, with env var taking precedence. Never log this value.
    pub fn resolved_uri(&self) -> Option<String> {
        let from_env = env::var(&self.uri_env).ok().filter(|s| !s.is_empty());
        from_env.or_else(|| {
            if self.uri.is_empty() {
                None
            } else {
                Some(self.uri.clone())
            }
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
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
    pub hourly_cron: String,
    pub daily_cron: String,
    pub timezone_offset_minutes: i32,
    pub include_ocr_text: bool,
    pub include_diff_regions: bool,
}

impl Default for SummaryConfig {
    fn default() -> Self {
        Self {
            hourly_enabled: false,
            daily_enabled: false,
            hourly_cron: "0 * * * *".to_string(),
            daily_cron: "0 0 * * *".to_string(),
            timezone_offset_minutes: 0,
            include_ocr_text: true,
            include_diff_regions: false,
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
            ],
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

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let cfg: Self = serde_json::from_str(&raw)
            .with_context(|| format!("parsing config {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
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
                         "summaries", "capture_descriptions", "chat", "mcp", "gui_settings"],
            "gui_settings_fields": GuiSettings::field_metadata(),
        });
        Ok(serde_json::to_string_pretty(&template)?)
    }

    pub fn validate(&self) -> Result<()> {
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
        if self.capture.screenshot_command.trim().is_empty() {
            bail!("capture.screenshot_command must not be empty");
        }
        if self.privacy.retention_days == 0 {
            bail!("privacy.retention_days must be >= 1");
        }
        if !matches!(self.diff.algorithm.as_str(), "xor" | "absdiff") {
            bail!("diff.algorithm must be 'xor' or 'absdiff'");
        }
        if !matches!(
            self.privacy.retention_mode.as_str(),
            "off" | "hash_only" | "cropped_diff" | "full_frame"
        ) {
            bail!("invalid privacy.retention_mode");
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
        if self.mcp.enabled && self.mcp.allow_https_only {
            for server in &self.mcp.servers {
                if server.enabled && !server.url.starts_with("https://") {
                    bail!("MCP server '{}' must use https", server.name);
                }
            }
        }
        self.compile_skip_patterns()?;
        Ok(())
    }

    /// Precompile all regexes so capture loop never pays regex parse cost.
    pub fn compile_skip_patterns(&self) -> Result<Vec<CompiledRule>> {
        let mut out = Vec::new();
        for (group, rules) in [
            ("builtin", &[][..]),
            ("extra", self.privacy.extra_skip_rules.as_slice()),
            ("allow", self.privacy.allow_rules.as_slice()),
        ] {
            for rule in rules {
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
                out.push(CompiledRule {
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
        for pattern in &self.privacy.skip_title_patterns {
            Regex::new(pattern)
                .with_context(|| format!("invalid skip_title_pattern '{pattern}'"))?;
        }
        for pattern in &self.privacy.skip_class_patterns {
            Regex::new(pattern)
                .with_context(|| format!("invalid skip_class_pattern '{pattern}'"))?;
        }
        Ok(out)
    }

    /// LevelDB directory for this config: explicit `daemon.db_path` or the
    /// data directory's default `leveldb` folder.
    pub fn event_log_dir(&self) -> PathBuf {
        self.daemon
            .db_path
            .clone()
            .unwrap_or_else(|| Self::data_dir().join("leveldb"))
    }

    pub fn default_path() -> PathBuf {
        if let Ok(p) = env::var("HYPRRECAL_CONFIG") {
            return PathBuf::from(p);
        }
        ProjectDirs::from("dev", "hyprrecal", "hyprrecal")
            .map(|d| d.config_dir().join("config.json"))
            .unwrap_or_else(|| PathBuf::from("config.json"))
    }

    pub fn data_dir() -> PathBuf {
        if let Ok(p) = env::var("HYPRRECAL_DATA_DIR") {
            return PathBuf::from(p);
        }
        ProjectDirs::from("dev", "hyprrecal", "hyprrecal")
            .map(|d| d.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("data"))
    }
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

pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
