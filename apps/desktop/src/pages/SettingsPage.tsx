import { useCallback, useEffect, useMemo, useState } from "react";
import {
  BrainIcon,
  CameraIcon,
  DatabaseIcon,
  MessageSquareIcon,
  SettingsIcon,
  ShieldIcon,
  SlidersHorizontalIcon,
} from "lucide-react";

import { Badge } from "@/components/kino/badge";
import { Button } from "@/components/kino/button";
import { Card, CardContent } from "@/components/kino/card";
import { Field, FieldDescription, FieldLabel } from "@/components/kino/field";
import { Input } from "@/components/kino/input";
import {
  SegmentedControl,
  SegmentedControlItem,
} from "@/components/kino/segmented-control";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/kino/select";
import { Spinner } from "@/components/kino/spinner";
import { Switch } from "@/components/kino/switch";
import { Textarea } from "@/components/kino/textarea";
import {
  SettingsGroup,
  SettingsNav,
  SettingsNavItem,
  SettingsPage as SettingsPageLayout,
  SettingsRow,
  SettingsSection,
} from "@/components/kino/settings-page/settings-page";
import { accentPreference, colorSchemePreference } from "@/components/kino/preferences";
import { fetchConfig, runningInsideTauri, saveConfig } from "@/lib/config";
import type { AppConfig } from "@/types/config";
import { buildConfig, lines, validate } from "@/lib/config-form";

function applyAppearance(config: AppConfig) {
  const theme = config.gui_settings.theme as "system" | "light" | "dark";
  if (["system", "light", "dark"].includes(theme)) colorSchemePreference.set(theme);
  const accent = config.gui_settings.accent as "hyprland" | "blue" | "green" | "rose";
  if (["hyprland", "blue", "green", "rose"].includes(accent)) accentPreference.set(accent);
}



export function SettingsPage() {
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [revision, setRevision] = useState(0);
  const [saveStatus, setSaveStatus] = useState<{ ok: boolean; message: string } | null>(null);

  const refresh = useCallback(async () => {
    if (!runningInsideTauri()) {
      setError("Run inside the Tauri shell to load and save settings.");
      setLoading(false);
      return;
    }
    try {
      const next = await fetchConfig();
      setConfig(next);
      applyAppearance(next);
      setRevision((r) => r + 1);
      setError(null);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const onSave = useCallback(
    async (values: Record<string, unknown>) => {
      // Every attempt gets a fresh banner: an older Saved/Error message must
      // not survive a submit the client or backend turned down.
      setSaveStatus(null);
      // The form only renders once a config has loaded.
      const loaded = config!;
      const fieldErrors = validate(values);
      if (fieldErrors) return fieldErrors;
      const next = buildConfig(loaded, values);
      try {
        const saved = await saveConfig(next);
        setConfig(saved);
        applyAppearance(saved);
        setRevision((r) => r + 1);
        setSaveStatus({ ok: true, message: "Settings saved to config.json." });
        return undefined;
      } catch (cause) {
        const message = cause instanceof Error ? cause.message : String(cause);
        setSaveStatus({ ok: false, message: `Save failed: ${message}` });
        // Highlight only fields we can identify with confidence. An error we
        // cannot attribute is still a failure: rethrow so Form keeps the
        // values unsaved instead of treating the submit as successful.
        if (message.includes("database")) return { "database.uri": message };
        if (message.includes("mcp") || message.includes("https")) return { "mcp.servers": message };
        throw cause;
      }
    },
    [config],
  );

  const defaults = config;
  const formKey = useMemo(() => `settings-${revision}`, [revision]);

  if (loading && !defaults) {
    return (
      <section className="flex items-center gap-2 p-6 text-sm text-muted-foreground">
        <Spinner /> Loading settings…
      </section>
    );
  }

  if (!defaults) {
    return (
      <section className="flex w-full flex-col gap-3">
        <h1 className="text-2xl font-medium tracking-tight">Settings</h1>
        <Card className="border-warning/30">
          <CardContent className="flex flex-wrap items-center gap-2 text-sm">
            <Badge variant="warning">Notice</Badge>
            <span className="text-muted-foreground">{error ?? "Settings unavailable."}</span>
            <Button size="sm" variant="outline" onClick={() => void refresh()}>Retry</Button>
          </CardContent>
        </Card>
      </section>
    );
  }

  return (
    <div key={formKey} className="w-full">
      {saveStatus ? (
        <Card className={`mb-4 ${saveStatus.ok ? "border-success/40" : "border-destructive/40"}`}>
          <CardContent className="flex flex-wrap items-center gap-2 text-sm">
            <Badge variant={saveStatus.ok ? "success" : "destructive"}>
              {saveStatus.ok ? "Saved" : "Error"}
            </Badge>
            <span className="text-muted-foreground min-w-0 flex-1">{saveStatus.message}</span>
            <Button size="xs" variant="ghost" onClick={() => setSaveStatus(null)}>Dismiss</Button>
          </CardContent>
        </Card>
      ) : null}
      {error ? (
        <Card className="mb-4 border-warning/30">
          <CardContent className="flex flex-wrap items-center gap-2 text-sm">
            <Badge variant="warning">Notice</Badge>
            <span className="text-muted-foreground min-w-0 flex-1">{error}</span>
          </CardContent>
        </Card>
      ) : null}
      <SettingsPageLayout
        title="Settings"
        description="The real config file used by the daemon and desktop app. Save writes config.json and asks a running daemon to reload."
        onSave={onSave}
      >
        <SettingsNav aria-label="Settings sections">
          <SettingsNavItem value="appearance" icon={<SlidersHorizontalIcon />}>Appearance</SettingsNavItem>
          <SettingsNavItem value="capture" icon={<CameraIcon />}>Capture</SettingsNavItem>
          <SettingsNavItem value="privacy" icon={<ShieldIcon />}>Privacy</SettingsNavItem>
          <SettingsNavItem value="ai" icon={<BrainIcon />}>AI services</SettingsNavItem>
          <SettingsNavItem value="projects" icon={<DatabaseIcon />}>Projects & data</SettingsNavItem>
          <SettingsNavItem value="chat" icon={<MessageSquareIcon />}>Chat & MCP</SettingsNavItem>
          <SettingsNavItem value="advanced" icon={<SettingsIcon />}>Advanced</SettingsNavItem>
        </SettingsNav>

        <SettingsSection value="appearance" title="Appearance" description="GUI preferences stored in config.json and applied to this app.">
          <SettingsGroup title="Look & feel">
            <SettingsRow name="gui_settings.theme" label="Theme" description="Light, dark, or follow the system." group>
              <SegmentedControl defaultValue={defaults.gui_settings.theme}>
                <SegmentedControlItem value="system">System</SegmentedControlItem>
                <SegmentedControlItem value="light">Light</SegmentedControlItem>
                <SegmentedControlItem value="dark">Dark</SegmentedControlItem>
              </SegmentedControl>
            </SettingsRow>
            <SettingsRow name="gui_settings.accent" label="Accent" description="Primary accent used by the UI theme." group>
              <SegmentedControl defaultValue={defaults.gui_settings.accent}>
                <SegmentedControlItem value="hyprland">Hyprland</SegmentedControlItem>
                <SegmentedControlItem value="blue">Blue</SegmentedControlItem>
                <SegmentedControlItem value="green">Green</SegmentedControlItem>
                <SegmentedControlItem value="rose">Rose</SegmentedControlItem>
              </SegmentedControl>
            </SettingsRow>
            <SettingsRow name="gui_settings.language" label="Language">
              <Select defaultValue={defaults.gui_settings.language} items={[{value:"en",label:"English"}]}>
                <SelectTrigger className="w-full @md:w-48"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="en">English</SelectItem>
                </SelectContent>
              </Select>
            </SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="Behavior">
            <SettingsRow name="gui_settings.start_on_login" label="Start on login" description="Launch HyprRecal when you sign in." layout="row">
              <Switch defaultChecked={defaults.gui_settings.start_on_login} />
            </SettingsRow>
            <SettingsRow name="gui_settings.minimize_to_tray" label="Minimize to tray" description="Keep running in the tray when closed." layout="row">
              <Switch defaultChecked={defaults.gui_settings.minimize_to_tray} />
            </SettingsRow>
            <SettingsRow name="gui_settings.show_tray_icon" label="Show tray icon" layout="row">
              <Switch defaultChecked={defaults.gui_settings.show_tray_icon} />
            </SettingsRow>
            <SettingsRow name="gui_settings.notifications" label="Notifications" layout="row">
              <Switch defaultChecked={defaults.gui_settings.notifications} />
            </SettingsRow>
            <SettingsRow name="gui_settings.compact_timeline" label="Compact timeline" layout="row">
              <Switch defaultChecked={defaults.gui_settings.compact_timeline} />
            </SettingsRow>
            <SettingsRow name="gui_settings.chart_animations" label="Chart animations" layout="row">
              <Switch defaultChecked={defaults.gui_settings.chart_animations} />
            </SettingsRow>
            <SettingsRow name="gui_settings.timeline_days" label="Timeline days" description="How many days the timeline shows by default.">
              <Input type="number" min={1} max={365} defaultValue={String(defaults.gui_settings.timeline_days)} />
            </SettingsRow>
            <SettingsRow name="gui_settings.dashboard_refresh_secs" label="Dashboard refresh (seconds)" description="Polling interval for dashboard/raw views.">
              <Input type="number" min={1} max={300} defaultValue={String(defaults.gui_settings.dashboard_refresh_secs)} />
            </SettingsRow>
            <SettingsRow name="gui_settings.default_workspace_filter" label="Default workspace filter">
              <Input defaultValue={defaults.gui_settings.default_workspace_filter} />
            </SettingsRow>
            <SettingsRow name="gui_settings.capture_interval_quick_presets" label="Capture interval presets" description="Comma or newline separated seconds.">
              <Input defaultValue={defaults.gui_settings.capture_interval_quick_presets.join(", ")} />
            </SettingsRow>
          </SettingsGroup>
        </SettingsSection>

        <SettingsSection value="capture" title="Capture" description="Controls how the daemon captures focused-window context.">
          <SettingsGroup title="Capture timing">
            <SettingsRow name="capture.interval_secs" label="Capture interval (seconds)" description="Default is 90 seconds.">
              <Input type="number" min={1} defaultValue={String(defaults.capture.interval_secs)} />
            </SettingsRow>
            <SettingsRow name="capture.timeout_ms" label="Capture timeout (ms)">
              <Input type="number" min={1} defaultValue={String(defaults.capture.timeout_ms)} />
            </SettingsRow>
            <SettingsRow name="capture.idle_debounce_secs" label="Idle debounce (seconds)" description="Wait after activity before treating the session as idle.">
              <Input type="number" min={0} defaultValue={String(defaults.capture.idle_debounce_secs)} />
            </SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="Capture behavior">
            <SettingsRow name="capture.capture_focused_window" label="Capture focused window only" description="Use focused-window capture when supported." layout="row">
              <Switch defaultChecked={defaults.capture.capture_focused_window} />
            </SettingsRow>
            <SettingsRow name="capture.enforce_skip_list" label="Enforce skip rules" description="Apply privacy skip/allow rules before capture and network work." layout="row">
              <Switch defaultChecked={defaults.capture.enforce_skip_list} />
            </SettingsRow>
            <SettingsRow name="capture.screenshot_command" label="Screenshot command" description="Command used to capture the screen/frame." layout="column">
              <Input defaultValue={defaults.capture.screenshot_command} className="font-mono" />
            </SettingsRow>
          </SettingsGroup>
        </SettingsSection>

        <SettingsSection value="privacy" title="Privacy" description="Skip rules and retention limits. Skipped windows are never OCR'd, embedded, or summarized.">
          <SettingsGroup title="Rules">
            <SettingsRow name="privacy.require_focus" label="Require focused window" description="Fail closed when focus cannot be determined." layout="row">
              <Switch defaultChecked={defaults.privacy.require_focus} />
            </SettingsRow>
            <SettingsRow name="privacy.use_builtin_skip_rules" label="Built-in skip rules" description="Skip common video players, games, and sensitive apps." layout="row">
              <Switch defaultChecked={defaults.privacy.use_builtin_skip_rules} />
            </SettingsRow>
            <SettingsRow name="privacy.skip_fullscreen" label="Skip fullscreen windows" layout="row">
              <Switch defaultChecked={defaults.privacy.skip_fullscreen} />
            </SettingsRow>
            <SettingsRow name="privacy.retention_mode" label="Retention mode" description="What captured content is kept.">
              <Select defaultValue={defaults.privacy.retention_mode} items={[
                {value:"off",label:"Off"},
                {value:"hash_only",label:"Hash only"},
                {value:"cropped_diff",label:"Cropped diff (default)"},
                {value:"full_frame",label:"Full frame (explicit opt-in)"},
              ]}>
                <SelectTrigger className="w-full @md:w-56"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="off">Off</SelectItem>
                  <SelectItem value="hash_only">Hash only</SelectItem>
                  <SelectItem value="cropped_diff">Cropped diff (default)</SelectItem>
                  <SelectItem value="full_frame">Full frame (explicit opt-in)</SelectItem>
                </SelectContent>
              </Select>
            </SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="Retention limits">
            <SettingsRow name="privacy.retention_days" label="Retention days">
              <Input type="number" min={1} defaultValue={String(defaults.privacy.retention_days)} />
            </SettingsRow>
            <SettingsRow name="privacy.max_cropped_regions" label="Max cropped regions">
              <Input type="number" min={1} defaultValue={String(defaults.privacy.max_cropped_regions)} />
            </SettingsRow>
            <SettingsRow name="privacy.max_cropped_bytes" label="Max cropped bytes">
              <Input type="number" min={1} defaultValue={String(defaults.privacy.max_cropped_bytes)} />
            </SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="Pattern rules">
            <SettingsRow name="privacy.skip_title_patterns" label="Skip title regexes" description="One regex per line." layout="column">
              <Textarea defaultValue={lines(defaults.privacy.skip_title_patterns)} className="font-mono text-xs" rows={4} />
            </SettingsRow>
            <SettingsRow name="privacy.skip_class_patterns" label="Skip class regexes" description="One regex per line." layout="column">
              <Textarea defaultValue={lines(defaults.privacy.skip_class_patterns)} className="font-mono text-xs" rows={4} />
            </SettingsRow>
            <SettingsRow name="privacy.extra_skip_rules" label="Extra skip rules (JSON)" description="Advanced: array of SkipRule objects." layout="column">
              <Textarea defaultValue={JSON.stringify(defaults.privacy.extra_skip_rules, null, 2)} className="font-mono text-xs" rows={6} />
            </SettingsRow>
            <SettingsRow name="privacy.allow_rules" label="Allow rules (JSON)" description="Advanced: allow rules override skips." layout="column">
              <Textarea defaultValue={JSON.stringify(defaults.privacy.allow_rules, null, 2)} className="font-mono text-xs" rows={6} />
            </SettingsRow>
          </SettingsGroup>
        </SettingsSection>

        <SettingsSection value="ai" title="AI services" description="Endpoints and model settings. API keys are referenced by env var name only.">
          <SettingsGroup title="OCR">
            <SettingsRow name="ocr.enabled" label="Enable OCR" layout="row">
              <Switch defaultChecked={defaults.ocr.enabled} />
            </SettingsRow>
            <SettingsRow name="ocr.endpoint" label="Endpoint" layout="column"><Input defaultValue={defaults.ocr.endpoint} /></SettingsRow>
            <SettingsRow name="ocr.model" label="Model"><Input defaultValue={defaults.ocr.model} /></SettingsRow>
            <SettingsRow name="ocr.language" label="Language"><Input defaultValue={defaults.ocr.language} /></SettingsRow>
            <SettingsRow name="ocr.api_key_env" label="API key env var"><Input defaultValue={defaults.ocr.api_key_env} className="font-mono" /></SettingsRow>
            <SettingsRow name="ocr.timeout_ms" label="Timeout (ms)"><Input type="number" min={1} defaultValue={String(defaults.ocr.timeout_ms)} /></SettingsRow>
            <SettingsRow name="ocr.max_retries" label="Max retries"><Input type="number" min={0} defaultValue={String(defaults.ocr.max_retries)} /></SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="Embeddings">
            <SettingsRow name="embeddings.enabled" label="Enable embeddings" layout="row"><Switch defaultChecked={defaults.embeddings.enabled} /></SettingsRow>
            <SettingsRow name="embeddings.endpoint" label="Endpoint" layout="column"><Input defaultValue={defaults.embeddings.endpoint} /></SettingsRow>
            <SettingsRow name="embeddings.model" label="Model"><Input defaultValue={defaults.embeddings.model} /></SettingsRow>
            <SettingsRow name="embeddings.dimensions" label="Dimensions"><Input type="number" min={1} defaultValue={String(defaults.embeddings.dimensions)} /></SettingsRow>
            <SettingsRow name="embeddings.api_key_env" label="API key env var"><Input defaultValue={defaults.embeddings.api_key_env} className="font-mono" /></SettingsRow>
            <SettingsRow name="embeddings.timeout_ms" label="Timeout (ms)"><Input type="number" min={1} defaultValue={String(defaults.embeddings.timeout_ms)} /></SettingsRow>
            <SettingsRow name="embeddings.max_retries" label="Max retries"><Input type="number" min={0} defaultValue={String(defaults.embeddings.max_retries)} /></SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="Vector store">
            <SettingsRow name="vector_store.enabled" label="Enable vector store" layout="row"><Switch defaultChecked={defaults.vector_store.enabled} /></SettingsRow>
            <SettingsRow name="vector_store.adapter" label="Adapter"><Input defaultValue={defaults.vector_store.adapter} /></SettingsRow>
            <SettingsRow name="vector_store.endpoint" label="Endpoint" layout="column"><Input defaultValue={defaults.vector_store.endpoint} /></SettingsRow>
            <SettingsRow name="vector_store.collection" label="Collection"><Input defaultValue={defaults.vector_store.collection} /></SettingsRow>
            <SettingsRow name="vector_store.api_key_env" label="API key env var"><Input defaultValue={defaults.vector_store.api_key_env} className="font-mono" /></SettingsRow>
            <SettingsRow name="vector_store.timeout_ms" label="Timeout (ms)"><Input type="number" min={1} defaultValue={String(defaults.vector_store.timeout_ms)} /></SettingsRow>
            <SettingsRow name="vector_store.max_retries" label="Max retries"><Input type="number" min={0} defaultValue={String(defaults.vector_store.max_retries)} /></SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="LLM">
            <SettingsRow name="llm.endpoint" label="Endpoint" layout="column"><Input defaultValue={defaults.llm.endpoint} /></SettingsRow>
            <SettingsRow name="llm.model" label="Model"><Input defaultValue={defaults.llm.model} /></SettingsRow>
            <SettingsRow name="llm.api_key_env" label="API key env var"><Input defaultValue={defaults.llm.api_key_env} className="font-mono" /></SettingsRow>
            <SettingsRow name="llm.max_tokens" label="Max tokens"><Input type="number" min={1} defaultValue={String(defaults.llm.max_tokens)} /></SettingsRow>
            <SettingsRow name="llm.temperature" label="Temperature"><Input type="number" step="any" min={0} max={2} defaultValue={String(defaults.llm.temperature)} /></SettingsRow>
            <SettingsRow name="llm.timeout_ms" label="Timeout (ms)"><Input type="number" min={1} defaultValue={String(defaults.llm.timeout_ms)} /></SettingsRow>
            <SettingsRow name="llm.max_retries" label="Max retries"><Input type="number" min={0} defaultValue={String(defaults.llm.max_retries)} /></SettingsRow>
          </SettingsGroup>
        </SettingsSection>

        <SettingsSection value="projects" title="Projects & data" description="Project inference, database, and summary jobs.">
          <SettingsGroup title="Project tracking">
            <SettingsRow name="project_tracking.enabled" label="Enable project tracking" layout="row"><Switch defaultChecked={defaults.project_tracking.enabled} /></SettingsRow>
            <SettingsRow name="project_tracking.ai_enabled" label="AI-assisted inference" layout="row"><Switch defaultChecked={defaults.project_tracking.ai_enabled} /></SettingsRow>
            <SettingsRow name="project_tracking.threshold" label="Confidence threshold" description="0 to 1. Below this, projects are not auto-accepted.">
              <Input type="number" min={0} max={1} step="any" defaultValue={String(defaults.project_tracking.threshold)} />
            </SettingsRow>
            <SettingsRow name="project_tracking.inference_interval_secs" label="Inference interval (seconds)">
              <Input type="number" min={1} defaultValue={String(defaults.project_tracking.inference_interval_secs)} />
            </SettingsRow>
            <SettingsRow name="project_tracking.predefined_rules" label="Predefined rules (JSON)" layout="column">
              <Textarea defaultValue={JSON.stringify(defaults.project_tracking.predefined_rules, null, 2)} className="font-mono text-xs" rows={6} />
            </SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="Database">
            <SettingsRow name="database.uri" label="Database URI" description="Leave blank to keep the redacted/existing value. Prefer env var for secrets." layout="column">
              <Input type="password" placeholder={defaults.database.uri === "[redacted]" ? "[redacted — leave blank to keep]" : "postgres://..."} defaultValue="" autoComplete="off" />
            </SettingsRow>
            <SettingsRow name="database.uri_env" label="Database URI env var"><Input defaultValue={defaults.database.uri_env} className="font-mono" /></SettingsRow>
            <SettingsRow name="database.schema" label="Schema"><Input defaultValue={defaults.database.schema} /></SettingsRow>
            <SettingsRow name="database.pool_size" label="Pool size"><Input type="number" min={1} defaultValue={String(defaults.database.pool_size)} /></SettingsRow>
            <SettingsRow name="database.connect_timeout_ms" label="Connect timeout (ms)"><Input type="number" min={1} defaultValue={String(defaults.database.connect_timeout_ms)} /></SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="Summaries">
            <SettingsRow name="summaries.hourly_enabled" label="Hourly summaries" layout="row"><Switch defaultChecked={defaults.summaries.hourly_enabled} /></SettingsRow>
            <SettingsRow name="summaries.daily_enabled" label="Daily summaries" layout="row"><Switch defaultChecked={defaults.summaries.daily_enabled} /></SettingsRow>
            <SettingsRow name="summaries.hourly_cron" label="Hourly cron"><Input defaultValue={defaults.summaries.hourly_cron} className="font-mono" /></SettingsRow>
            <SettingsRow name="summaries.daily_cron" label="Daily cron"><Input defaultValue={defaults.summaries.daily_cron} className="font-mono" /></SettingsRow>
            <SettingsRow name="summaries.timezone_offset_minutes" label="Timezone offset (minutes)"><Input type="number" defaultValue={String(defaults.summaries.timezone_offset_minutes)} /></SettingsRow>
            <SettingsRow name="summaries.include_ocr_text" label="Include OCR text" layout="row"><Switch defaultChecked={defaults.summaries.include_ocr_text} /></SettingsRow>
            <SettingsRow name="summaries.include_diff_regions" label="Include diff regions" layout="row"><Switch defaultChecked={defaults.summaries.include_diff_regions} /></SettingsRow>
          </SettingsGroup>
        </SettingsSection>

        <SettingsSection value="chat" title="Chat & MCP" description="Copilot behavior and optional MCP servers.">
          <SettingsGroup title="Chat">
            <SettingsRow name="chat.enabled" label="Enable chat" layout="row"><Switch defaultChecked={defaults.chat.enabled} /></SettingsRow>
            <SettingsRow name="chat.cite_evidence" label="Cite evidence" layout="row"><Switch defaultChecked={defaults.chat.cite_evidence} /></SettingsRow>
            <SettingsRow name="chat.top_k" label="Top K results"><Input type="number" min={1} defaultValue={String(defaults.chat.top_k)} /></SettingsRow>
            <SettingsRow name="chat.max_context_chars" label="Max context chars"><Input type="number" min={1} defaultValue={String(defaults.chat.max_context_chars)} /></SettingsRow>
            <SettingsRow name="chat.allowed_tools" label="Allowed tools" description="One per line or comma separated." layout="column">
              <Textarea defaultValue={lines(defaults.chat.allowed_tools)} className="font-mono text-xs" rows={4} />
            </SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="MCP servers">
            <SettingsRow name="mcp.enabled" label="Enable MCP" layout="row"><Switch defaultChecked={defaults.mcp.enabled} /></SettingsRow>
            <SettingsRow name="mcp.allow_https_only" label="HTTPS only" description="Recommended. Reject non-HTTPS MCP servers." layout="row">
              <Switch defaultChecked={defaults.mcp.allow_https_only} />
            </SettingsRow>
            <SettingsRow name="mcp.timeout_ms" label="Timeout (ms)"><Input type="number" min={1} defaultValue={String(defaults.mcp.timeout_ms)} /></SettingsRow>
            <SettingsRow name="mcp.servers" label="Servers (JSON)" description="Array of {name,url,enabled,api_key_env}. URL must be https when HTTPS-only is enabled." layout="column">
              <Textarea defaultValue={JSON.stringify(defaults.mcp.servers, null, 2)} className="font-mono text-xs" rows={8} />
            </SettingsRow>
          </SettingsGroup>
        </SettingsSection>

        <SettingsSection value="advanced" title="Advanced" description="Daemon/runtime settings. Changes are saved to config.json; some may require daemon restart/reload.">
          <SettingsGroup title="Daemon">
            <SettingsRow name="daemon.instance" label="Hyprland instance signature" description="Usually auto-detected.">
              <Input defaultValue={defaults.daemon.instance} className="font-mono" />
            </SettingsRow>
            <SettingsRow name="daemon.log_level" label="Log level">
              <Select defaultValue={defaults.daemon.log_level} items={["trace","debug","info","warn","error"].map(v=>({value:v,label:v}))}>
                <SelectTrigger className="w-full @md:w-40"><SelectValue /></SelectTrigger>
                <SelectContent>
                  {["trace","debug","info","warn","error"].map((v) => <SelectItem key={v} value={v}>{v}</SelectItem>)}
                </SelectContent>
              </Select>
            </SettingsRow>
            <SettingsRow name="daemon.log_json" label="JSON logs" layout="row"><Switch defaultChecked={defaults.daemon.log_json} /></SettingsRow>
            <SettingsRow name="daemon.shutdown_timeout_ms" label="Shutdown timeout (ms)"><Input type="number" min={1} defaultValue={String(defaults.daemon.shutdown_timeout_ms)} /></SettingsRow>
            <SettingsRow name="daemon.sock_path" label="Socket path override" layout="column"><Input defaultValue={defaults.daemon.sock_path ?? ""} className="font-mono" /></SettingsRow>
            <SettingsRow name="daemon.db_path" label="DB path override" layout="column"><Input defaultValue={defaults.daemon.db_path ?? ""} className="font-mono" /></SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="Diff / change detection">
            <SettingsRow name="diff.algorithm" label="Algorithm">
              <Select defaultValue={defaults.diff.algorithm} items={[{value:"absdiff",label:"absdiff"},{value:"xor",label:"xor"}]}>
                <SelectTrigger className="w-full @md:w-40"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="absdiff">absdiff</SelectItem>
                  <SelectItem value="xor">xor</SelectItem>
                </SelectContent>
              </Select>
            </SettingsRow>
            <SettingsRow name="diff.pixel_threshold" label="Pixel threshold (0-255)"><Input type="number" min={0} max={255} defaultValue={String(defaults.diff.pixel_threshold)} /></SettingsRow>
            <SettingsRow name="diff.min_component_pixels" label="Min component pixels"><Input type="number" min={0} defaultValue={String(defaults.diff.min_component_pixels)} /></SettingsRow>
            <SettingsRow name="diff.region_padding" label="Region padding (px)"><Input type="number" min={0} defaultValue={String(defaults.diff.region_padding)} /></SettingsRow>
            <SettingsRow name="diff.idle_changed_ratio" label="Idle changed ratio"><Input type="number" min={0} step="any" defaultValue={String(defaults.diff.idle_changed_ratio)} /></SettingsRow>
            <SettingsRow name="diff.grayscale" label="Grayscale compare" layout="row"><Switch defaultChecked={defaults.diff.grayscale} /></SettingsRow>
          </SettingsGroup>
          <SettingsGroup title="Notes">
            <Field className="p-(--surface-padding)">
              <FieldLabel>How saving works</FieldLabel>
              <FieldDescription>
                Save validates and writes the full config to the daemon config path. A running daemon is sent SIGUSR2 to reload. Secret values (like database URI) are redacted in the UI; leaving the DB URI blank keeps the existing value.
              </FieldDescription>
            </Field>
          </SettingsGroup>
        </SettingsSection>
      </SettingsPageLayout>
    </div>
  );
}
