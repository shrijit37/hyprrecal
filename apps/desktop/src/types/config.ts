export type SkipRule = {
  id: string;
  class_regex: string | null;
  title_regex: string | null;
  workspace: number | null;
  skip_capture: boolean;
  skip_ocr: boolean;
  skip_embedding: boolean;
  skip_llm: boolean;
  reason: string;
};

export type ProjectRule = {
  name: string;
  class_regex: string | null;
  title_regex: string | null;
  workspace: number | null;
  priority: number;
};

export type McpServer = {
  name: string;
  url: string;
  enabled: boolean;
  api_key_env: string;
};

export type AppConfig = {
  version: number;
  daemon: {
    instance: string;
    sock_path: string | null;
    log_json: boolean;
    log_level: string;
    db_path: string | null;
    shutdown_timeout_ms: number;
  };
  capture: {
    interval_secs: number;
    timeout_ms: number;
    screenshot_command: string;
    capture_focused_window: boolean;
    enforce_skip_list: boolean;
    idle_debounce_secs: number;
  };
  privacy: {
    retention_mode: string;
    require_focus: boolean;
    use_builtin_skip_rules: boolean;
    skip_fullscreen: boolean;
    skip_title_patterns: string[];
    skip_class_patterns: string[];
    extra_skip_rules: SkipRule[];
    allow_rules: SkipRule[];
    retention_days: number;
    max_cropped_regions: number;
    max_cropped_bytes: number;
  };
  diff: {
    algorithm: string;
    pixel_threshold: number;
    min_component_pixels: number;
    region_padding: number;
    idle_changed_ratio: number;
    grayscale: boolean;
  };
  ocr: {
    enabled: boolean;
    endpoint: string;
    api_key_env: string;
    model: string;
    language: string;
    timeout_ms: number;
    max_retries: number;
  };
  embeddings: {
    enabled: boolean;
    endpoint: string;
    api_key_env: string;
    model: string;
    dimensions: number;
    timeout_ms: number;
    max_retries: number;
  };
  vector_store: {
    enabled: boolean;
    adapter: string;
    endpoint: string;
    api_key_env: string;
    collection: string;
    timeout_ms: number;
    max_retries: number;
  };
  database: {
    uri: string;
    uri_env: string;
    schema: string;
    pool_size: number;
    connect_timeout_ms: number;
  };
  llm: {
    endpoint: string;
    api_key_env: string;
    model: string;
    timeout_ms: number;
    max_retries: number;
    max_tokens: number;
    temperature: number;
  };
  project_tracking: {
    enabled: boolean;
    threshold: number;
    ai_enabled: boolean;
    inference_interval_secs: number;
    predefined_rules: ProjectRule[];
  };
  summaries: {
    hourly_enabled: boolean;
    daily_enabled: boolean;
    hourly_cron: string;
    daily_cron: string;
    timezone_offset_minutes: number;
    include_ocr_text: boolean;
    include_diff_regions: boolean;
  };
  chat: {
    enabled: boolean;
    top_k: number;
    max_context_chars: number;
    cite_evidence: boolean;
    allowed_tools: string[];
  };
  mcp: {
    enabled: boolean;
    allow_https_only: boolean;
    timeout_ms: number;
    servers: McpServer[];
  };
  gui_settings: {
    theme: string;
    accent: string;
    language: string;
    start_on_login: boolean;
    minimize_to_tray: boolean;
    show_tray_icon: boolean;
    notifications: boolean;
    compact_timeline: boolean;
    timeline_days: number;
    chart_animations: boolean;
    default_workspace_filter: string;
    capture_interval_quick_presets: number[];
    dashboard_refresh_secs: number;
  };
};
