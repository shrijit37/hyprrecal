import type { AppConfig } from "@/types/config";

const text = (value: unknown, fallback = "") =>
  typeof value === "string" ? value : String(value ?? fallback);

export const bool = (value: unknown, fallback: boolean) =>
  value === undefined || value === null || value === ""
    ? fallback
    : value === true || value === "on" || value === "true";

export const num = (value: unknown, fallback: number) => {
  if (value === undefined || value === null) return fallback;
  const raw = typeof value === "string" ? value.trim() : value;
  if (raw === "") return fallback;
  const n = typeof raw === "number" ? raw : Number(raw);
  return Number.isFinite(n) ? n : fallback;
};

export const int = (value: unknown, fallback: number) => Math.round(num(value, fallback));

export const strList = (value: unknown) =>
  text(value)
    .split(/\n|,/)
    .map((s) => s.trim())
    .filter(Boolean);

// Regex patterns may legally contain commas (e.g. `a{1,3}` or `(foo,bar)`),
// so the skip-pattern textareas must be split on newlines only.
export const lineList = (value: unknown) =>
  text(value)
    .split("\n")
    .map((s) => s.trim())
    .filter(Boolean);

export const numList = (value: unknown) =>
  strList(value)
    .map((s) => Number(s))
    .filter((n) => Number.isFinite(n));

export const jsonOr = <T,>(value: unknown, fallback: T): T => {
  const raw = text(value).trim();
  if (!raw) return fallback;
  try {
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
};

export function lines(items: string[] | number[] | undefined): string {
  return (items ?? []).join("\n");
}

export function buildConfig(base: AppConfig, v: Record<string, unknown>): AppConfig {
  return {
    ...base,
    daemon: {
      ...base.daemon,
      instance: text(v["daemon.instance"], base.daemon.instance),
      log_level: text(v["daemon.log_level"], base.daemon.log_level),
      log_json: bool(v["daemon.log_json"], base.daemon.log_json),
      shutdown_timeout_ms: int(v["daemon.shutdown_timeout_ms"], base.daemon.shutdown_timeout_ms),
      sock_path: text(v["daemon.sock_path"]).trim() || null,
      db_path: text(v["daemon.db_path"]).trim() || null,
    },
    capture: {
      ...base.capture,
      interval_secs: Math.max(1, int(v["capture.interval_secs"], base.capture.interval_secs)),
      timeout_ms: Math.max(1, int(v["capture.timeout_ms"], base.capture.timeout_ms)),
      screenshot_command: text(v["capture.screenshot_command"], base.capture.screenshot_command),
      capture_focused_window: bool(v["capture.capture_focused_window"], base.capture.capture_focused_window),
      enforce_skip_list: bool(v["capture.enforce_skip_list"], base.capture.enforce_skip_list),
      idle_debounce_secs: Math.max(0, int(v["capture.idle_debounce_secs"], base.capture.idle_debounce_secs)),
    },
    privacy: {
      ...base.privacy,
      retention_mode: text(v["privacy.retention_mode"], base.privacy.retention_mode),
      require_focus: bool(v["privacy.require_focus"], base.privacy.require_focus),
      use_builtin_skip_rules: bool(v["privacy.use_builtin_skip_rules"], base.privacy.use_builtin_skip_rules),
      skip_fullscreen: bool(v["privacy.skip_fullscreen"], base.privacy.skip_fullscreen),
      skip_title_patterns: lineList(v["privacy.skip_title_patterns"]),
      skip_class_patterns: lineList(v["privacy.skip_class_patterns"]),
      retention_days: Math.max(1, int(v["privacy.retention_days"], base.privacy.retention_days)),
      max_cropped_regions: Math.max(1, int(v["privacy.max_cropped_regions"], base.privacy.max_cropped_regions)),
      max_cropped_bytes: Math.max(1, int(v["privacy.max_cropped_bytes"], base.privacy.max_cropped_bytes)),
      extra_skip_rules: jsonOr(v["privacy.extra_skip_rules"], base.privacy.extra_skip_rules),
      allow_rules: jsonOr(v["privacy.allow_rules"], base.privacy.allow_rules),
    },
    diff: {
      ...base.diff,
      algorithm: text(v["diff.algorithm"], base.diff.algorithm),
      pixel_threshold: Math.min(255, Math.max(0, int(v["diff.pixel_threshold"], base.diff.pixel_threshold))),
      min_component_pixels: Math.max(0, int(v["diff.min_component_pixels"], base.diff.min_component_pixels)),
      region_padding: Math.max(0, int(v["diff.region_padding"], base.diff.region_padding)),
      idle_changed_ratio: Math.max(0, num(v["diff.idle_changed_ratio"], base.diff.idle_changed_ratio)),
      grayscale: bool(v["diff.grayscale"], base.diff.grayscale),
    },
    ocr: {
      ...base.ocr,
      enabled: bool(v["ocr.enabled"], base.ocr.enabled),
      endpoint: text(v["ocr.endpoint"], base.ocr.endpoint),
      api_key_env: text(v["ocr.api_key_env"], base.ocr.api_key_env),
      model: text(v["ocr.model"], base.ocr.model),
      language: text(v["ocr.language"], base.ocr.language),
      timeout_ms: Math.max(1, int(v["ocr.timeout_ms"], base.ocr.timeout_ms)),
      max_retries: Math.max(0, int(v["ocr.max_retries"], base.ocr.max_retries)),
    },
    embeddings: {
      ...base.embeddings,
      enabled: bool(v["embeddings.enabled"], base.embeddings.enabled),
      endpoint: text(v["embeddings.endpoint"], base.embeddings.endpoint),
      api_key_env: text(v["embeddings.api_key_env"], base.embeddings.api_key_env),
      model: text(v["embeddings.model"], base.embeddings.model),
      dimensions: Math.max(1, int(v["embeddings.dimensions"], base.embeddings.dimensions)),
      timeout_ms: Math.max(1, int(v["embeddings.timeout_ms"], base.embeddings.timeout_ms)),
      max_retries: Math.max(0, int(v["embeddings.max_retries"], base.embeddings.max_retries)),
    },
    vector_store: {
      ...base.vector_store,
      enabled: bool(v["vector_store.enabled"], base.vector_store.enabled),
      adapter: text(v["vector_store.adapter"], base.vector_store.adapter),
      endpoint: text(v["vector_store.endpoint"], base.vector_store.endpoint),
      api_key_env: text(v["vector_store.api_key_env"], base.vector_store.api_key_env),
      collection: text(v["vector_store.collection"], base.vector_store.collection),
      timeout_ms: Math.max(1, int(v["vector_store.timeout_ms"], base.vector_store.timeout_ms)),
      max_retries: Math.max(0, int(v["vector_store.max_retries"], base.vector_store.max_retries)),
    },
    database: {
      ...base.database,
      uri: text(v["database.uri"], base.database.uri),
      uri_env: text(v["database.uri_env"], base.database.uri_env),
      schema: text(v["database.schema"], base.database.schema),
      pool_size: Math.max(1, int(v["database.pool_size"], base.database.pool_size)),
      connect_timeout_ms: Math.max(1, int(v["database.connect_timeout_ms"], base.database.connect_timeout_ms)),
    },
    llm: {
      ...base.llm,
      endpoint: text(v["llm.endpoint"], base.llm.endpoint),
      api_key_env: text(v["llm.api_key_env"], base.llm.api_key_env),
      model: text(v["llm.model"], base.llm.model),
      timeout_ms: Math.max(1, int(v["llm.timeout_ms"], base.llm.timeout_ms)),
      max_retries: Math.max(0, int(v["llm.max_retries"], base.llm.max_retries)),
      max_tokens: Math.max(1, int(v["llm.max_tokens"], base.llm.max_tokens)),
      temperature: num(v["llm.temperature"], base.llm.temperature),
    },
    project_tracking: {
      ...base.project_tracking,
      enabled: bool(v["project_tracking.enabled"], base.project_tracking.enabled),
      threshold: Math.min(1, Math.max(0, num(v["project_tracking.threshold"], base.project_tracking.threshold))),
      ai_enabled: bool(v["project_tracking.ai_enabled"], base.project_tracking.ai_enabled),
      inference_interval_secs: Math.max(1, int(v["project_tracking.inference_interval_secs"], base.project_tracking.inference_interval_secs)),
      predefined_rules: jsonOr(v["project_tracking.predefined_rules"], base.project_tracking.predefined_rules),
    },
    summaries: {
      ...base.summaries,
      hourly_enabled: bool(v["summaries.hourly_enabled"], base.summaries.hourly_enabled),
      daily_enabled: bool(v["summaries.daily_enabled"], base.summaries.daily_enabled),
      hourly_cron: text(v["summaries.hourly_cron"], base.summaries.hourly_cron),
      daily_cron: text(v["summaries.daily_cron"], base.summaries.daily_cron),
      timezone_offset_minutes: int(v["summaries.timezone_offset_minutes"], base.summaries.timezone_offset_minutes),
      include_ocr_text: bool(v["summaries.include_ocr_text"], base.summaries.include_ocr_text),
      include_diff_regions: bool(v["summaries.include_diff_regions"], base.summaries.include_diff_regions),
    },
    chat: {
      ...base.chat,
      enabled: bool(v["chat.enabled"], base.chat.enabled),
      top_k: Math.max(1, int(v["chat.top_k"], base.chat.top_k)),
      max_context_chars: Math.max(1, int(v["chat.max_context_chars"], base.chat.max_context_chars)),
      cite_evidence: bool(v["chat.cite_evidence"], base.chat.cite_evidence),
      allowed_tools: strList(v["chat.allowed_tools"]),
    },
    mcp: {
      ...base.mcp,
      enabled: bool(v["mcp.enabled"], base.mcp.enabled),
      allow_https_only: bool(v["mcp.allow_https_only"], base.mcp.allow_https_only),
      timeout_ms: Math.max(1, int(v["mcp.timeout_ms"], base.mcp.timeout_ms)),
      servers: jsonOr(v["mcp.servers"], base.mcp.servers),
    },
    gui_settings: {
      ...base.gui_settings,
      theme: text(v["gui_settings.theme"], base.gui_settings.theme),
      accent: text(v["gui_settings.accent"], base.gui_settings.accent),
      language: text(v["gui_settings.language"], base.gui_settings.language),
      start_on_login: bool(v["gui_settings.start_on_login"], base.gui_settings.start_on_login),
      minimize_to_tray: bool(v["gui_settings.minimize_to_tray"], base.gui_settings.minimize_to_tray),
      show_tray_icon: bool(v["gui_settings.show_tray_icon"], base.gui_settings.show_tray_icon),
      notifications: bool(v["gui_settings.notifications"], base.gui_settings.notifications),
      compact_timeline: bool(v["gui_settings.compact_timeline"], base.gui_settings.compact_timeline),
      chart_animations: bool(v["gui_settings.chart_animations"], base.gui_settings.chart_animations),
      timeline_days: Math.max(1, int(v["gui_settings.timeline_days"], base.gui_settings.timeline_days)),
      default_workspace_filter: text(v["gui_settings.default_workspace_filter"], base.gui_settings.default_workspace_filter),
      capture_interval_quick_presets: numList(v["gui_settings.capture_interval_quick_presets"]),
      dashboard_refresh_secs: Math.max(1, int(v["gui_settings.dashboard_refresh_secs"], base.gui_settings.dashboard_refresh_secs)),
    },
  };
}

export function validate(v: Record<string, unknown>): Record<string, string> | undefined {
  const errors: Record<string, string> = {};
  const jsonFields = [
    "privacy.extra_skip_rules",
    "privacy.allow_rules",
    "project_tracking.predefined_rules",
    "mcp.servers",
  ] as const;
  for (const key of jsonFields) {
    const raw = text(v[key]).trim();
    if (!raw) continue;
    try {
      JSON.parse(raw);
    } catch {
      errors[key] = "Must be valid JSON.";
    }
  }
  const ratio = num(v["diff.idle_changed_ratio"], NaN);
  if (!Number.isFinite(ratio) || ratio < 0) errors["diff.idle_changed_ratio"] = "Must be a number >= 0.";
  const threshold = num(v["project_tracking.threshold"], NaN);
  if (!Number.isFinite(threshold) || threshold < 0 || threshold > 1) {
    errors["project_tracking.threshold"] = "Must be between 0 and 1.";
  }
  return Object.keys(errors).length ? errors : undefined;
}
