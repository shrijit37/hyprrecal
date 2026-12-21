# AGENTS.md

## Project

HyprRecal is a screen memory and work copilot for Hyprland. It is local-first
and lightweight.

The project is a lightweight alternative to Pieces OS. It is optimized for
Hyprland.

The Rust daemon watches the focused Hyprland window. It captures screenshots at
a set interval. It detects visual changes and stores time-backed records. It
runs optional OCR, embedding, LLM, and MCP jobs. A Rust-native desktop app
(Native Shell) embeds the daemon. The app shows the data in a native UI.

Core product intent:

- Infer the current work from the focused window.
- Record rich context with timestamps. Do not record opaque screen snapshots.
- Use the context for project tracking, summaries, search, and notes.
- Keep CPU, memory, storage, and GPU use very low.
- Treat Hyprland as a first-class platform. Do not treat it as an afterthought.

`AGENTS.md` is the authoritative document for coding agents. Read it before you
make changes.

## Non-negotiable rules

- Keep the daemon and GUI very lightweight. Prefer event-driven code to polling.
  Avoid busy loops. Avoid unnecessary allocations and copies.
- Put Hyprland first. Use native Hyprland interfaces when possible. Degrade
  gracefully on other systems.
- Keep data local when practical. Network calls must be explicit, bounded, and
  retryable. Network calls must never block the capture loop.
- Record all data with timestamps and provenance. Every observation, derivation,
  and job output must have an explicit timestamp and source.
- Do not store full screenshots permanently. The default mode stores cropped
  diffs and metadata. `privacy.retention_mode = "curated"` keeps originals until
  a summary deletes them. `full_frame` keeps full screenshots under normal
  retention. Crops expire after `privacy.crop_ttl_hours`.
- Obey skip lists and privacy rules. Never infer, upload, OCR, embed, or
  summarize a skipped window.
- Get secrets (API keys, database URIs, tokens) from environment variables.
  Never put secrets in source files, config logs, or exported snapshots.
- Prefer simple, explicit code. Use small modules, clear invariants, typed
  boundaries, and no hidden global state.
- Remove unused code and dependencies. Do not hide them with
  `#[allow(dead_code)]`. Do not silently reduce scope. If a feature is not
  implemented, add a concrete TODO in the code and report it in the final reply.

## Repository layout

One crate. The daemon core is a module tree. The GUI is feature-gated on top of
it. There is one Cargo workspace and one lockfile.

```text
apps/desktop-native/
  Cargo.toml             One crate, two binaries, `gui` feature (default on)
  nsh.json               NSH app manifest (GUI build)
  migrations/            Forward-only SQL migrations ({{schema}}.runs)
  src/
    composition.rs       Composition root: wires adapters, IPC, PID, locks, and lifecycle
    daemon/              Daemon core: focus, capture, diff, records, jobs, copilot, ports
    adapters/            Port implementations: LevelDB, filesystem, HTTP, IPC server,
                         process, locks, MCP server/client
    backend/             GUI data access facade (feature `gui`)
    ui/                  NSH pages and components (feature `gui`)
    lib.rs               `pub mod daemon`, `pub mod adapters`, `pub mod composition`;
                         GUI modules under `cfg(feature = "gui")`
    main.rs              GUI entry, `hyprrecal-desktop-native` (needs `gui`)
    bin/
      hyprrecal-daemon.rs Headless CLI: run, check, reload-config, migrate-db,
                           gui-schema, init-config, summarize, mcp-server, query
  tests/
    app.rs               Headless NSH UI tests (needs `gui`)
    architecture.rs      Dependency-direction guard test
    daemon_integration.rs Daemon integration tests (real LevelDB)
scripts/
  dev.sh                 Run the headless daemon alone in development
  start.sh               Run the native GUI and embedded daemon in dev
  package.sh             Build one installable package with `nsh package`
  install.sh             Install or uninstall the packaged binary and desktop entry
.github/workflows/ci.yml Lint and test jobs for the GUI and headless builds
```

Do not add separate `core/`, `ocr/`, `embeddings/`, `storage/`, `jobs/`, or
`mcp/` trees. Shared domain rules live in `apps/desktop-native/src/daemon/`.
Both the GUI and the headless daemon use them. Adapters in
`apps/desktop-native/src/adapters/` implement the ports the core defines in
`daemon/ports.rs`. The composition root in
`apps/desktop-native/src/composition.rs` wires adapters into `DaemonDeps`.
The `daemon` module must not import `adapters`, `backend`, `ui`, or
`composition`. It must not call filesystem, process, HTTP, database, or image
codecs directly. The `ui` module must not import `daemon`, `adapters`, or
`composition`; it reads data and config through the `backend` facade.
`tests/architecture.rs` enforces these rules. Use-case tests use the in-memory
port fakes in `daemon/test_support.rs`. Keep small real-LevelDB coverage in
adapter and integration tests.
Keep documentation in the READMEs unless you add a dedicated `docs/`
directory.

Build the daemon alone with
`cargo build --no-default-features --bin hyprrecal-daemon`. Build the GUI with
`cargo build` or `nsh package`.

## Data flow

1. Focus inference: `apps/desktop-native/src/adapters/hyprland.rs` reads
   `activewindow` from the Hyprland IPC socket. The pure parser and skip policy
   live in `apps/desktop-native/src/daemon/focus.rs`. The adapter
   parses the app class, title, workspace, monitor, pid,
   fullscreen state, and geometry (`at`, `size`). It enriches context with the
   process name, browser tab, and terminal child process and working directory.
   If no window is focused, the daemon records an empty focus observation and
   continues. If the socket is not available, the daemon fails closed unless
   `privacy.require_focus` is false.
2. Skip validation: built-in categories and configurable class, title, and
   workspace rules decide if capture, OCR, embedding, and LLM context are
   allowed. The daemon evaluates skip rules before capture and again before
   network operations. It logs skipped observations without frame content.
3. Capture: `apps/desktop-native/src/adapters/capture.rs` runs the set screenshot command (default
   `grim -t png -`) behind the `ScreenCapture` port. `daemon/capture.rs` holds the value types. `capture.mode = "interval"` captures every
   `capture.interval_secs` (default 90 s). `capture.mode = "smart"` listens to
   Hyprland events through `adapters/hypr_events.rs`, enforces
   `capture.smart_min_interval_secs`, and uses `capture.smart_max_interval_secs`
   as a heartbeat. If `capture.capture_focused_window` is true and the
   compositor reports usable geometry, `grim` gets `-g "x,y wxh"`. If geometry is
   missing or invalid, the daemon skips the run (fail closed). Other screenshot
   commands use their set behavior. After an idle frame, the next capture delay
   is the larger of `capture.interval_secs` and `capture.idle_debounce_secs`.
4. Change detection: compare the frame SHA-256 with the previous frame. An
   unchanged hash skips diff work and produces no-change stats. Otherwise convert
   the PNG to grayscale when set, compare it with the previous frame using
   pixel-wise XOR or absolute difference, apply the pixel threshold, and run
   connected component labeling with padding and bounds. Crop each region to a
   PNG and store its hash and byte size. Crop files expire after
   `privacy.crop_ttl_hours`.
5. No-op handling: if the changed ratio is below the idle threshold, record an
   idle observation (`idle` and `diff_result` with `is_idle = true`). Do not run
   OCR or embedding.
6. Persistence: append every record to the LevelDB event log with a timestamped
   key. Write a `capture_manifest` for each changed or idle frame, then a
   `capture_run`. OCR links to the original `run_id` and crop path. The async
   worker emits `capture_processed` after it finishes a capture. The activity
   bar uses this event.
7. Async worker: OCR, embeddings, and vector-store upserts run on a separate
   worker task. PostgreSQL writes use a separate bounded writer queue. The
   capture loop never waits for network or database calls. If a queue is full,
   the daemon drops the work and logs `work_dropped` or `postgres_error`. OCR
   results are cached by crop hash.
8. Jobs: `apps/desktop-native/src/daemon/jobs.rs` schedules project inference, hourly, daily, and
   weekly summaries, AI capture descriptions, advisory memory patterns, and
   retention cleanup every 15 minutes. It records each job output as an event. Custom
   summaries enter through `JobCommand::Summarize`. LLM jobs stay disabled until
   the endpoints are set. Summaries include bounded activity groups and optional
   curation of `curated` originals through `curation.rs`.
9. Desktop reads: `apps/desktop-native/src/adapters/ipc_server.rs` serves `GET /snapshot`,
   `POST /summary`, and `POST /models` on a user-only Unix socket. The snapshot has a bounded
   recent-event tail, the rolling 24-hour activity window, and the `models`
   status list. `POST /models` takes `{"action": "download"|"cancel"|"delete",
   "model": "<id>"}`. The manager returns 202 when it accepts the action. It
   returns 409 for an unknown model or a conflict. It returns 400 for a bad
   body and 503 when no model manager runs. The GUI also reads
   config, notes, and crops directly. It starts an embedded daemon when no
   external daemon runs. `hyprrecal-daemon summarize --minutes N` sends a custom
   trigger to the running daemon.
10. Copilot: `apps/desktop-native/src/daemon/copilot.rs` owns the shared tool
    specs, prompt assembly, reply parsing, and read-only capture tool execution.
    Local tools include notes, `search_captures`, `get_capture`,
    `list_summaries`, `list_projects`, `memory_insights`, `vector_query`, and
    optional `web_search`. `apps/desktop-native/src/backend/chat.rs` runs the
    bounded tool loop and session storage. Blocking provider calls live in
    `apps/desktop-native/src/adapters/provider_http.rs`. The loop also uses
    allow-listed HTTPS MCP tools from `apps/desktop-native/src/adapters/mcp.rs`.
    The UI shows tool calls, results, sources, and errors as structured
    components. `apps/desktop-native/src/adapters/mcp_server.rs` exposes a
    read-only stdio MCP server with the same capture, summary, project, memory,
    and vector views. Every reader joins canonical records and honors
    tombstones.

## Configuration

Config is one typed JSON document: `~/.config/hyprrecal/config.json` (override
with `HYPRRECAL_CONFIG`).

The `apps/desktop-native` Settings page edits this file. It validates values
with `Config::validate`, hides secret values, and keeps the stored database URI
unless the user replaces it. It asks a running daemon to reload. The embedded
app delivers the reload in-process. An external daemon receives SIGUSR2
(`hyprrecal-daemon reload-config`). The daemon rejects an invalid reload and
keeps the previous config active.

Key settings are in nested `config.json` groups (see `apps/desktop-native/src/daemon/config.rs`):

- `daemon`: Hyprland instance, optional `sock_path` and `db_path`, log level,
  and log format.
- `capture`: `mode` (`interval` default or `smart`), `interval_secs` (default
  90), `smart_min_interval_secs` (15), `smart_max_interval_secs` (180),
  `timeout_ms`, `screenshot_command` (default `grim -t png -`),
  `capture_focused_window`, `enforce_skip_list`, and `idle_debounce_secs`.
- `privacy`: `retention_mode` (`off`, `hash_only`, `cropped_diff` default,
  `curated`, `full_frame`), `crop_ttl_hours` (default 3), `require_focus`,
  `use_builtin_skip_rules`, `skip_fullscreen`, title and class patterns, and
  extra skip and allow rules. Limits: `retention_days` (default 30),
  `max_cropped_regions` (16), and `max_cropped_bytes` (8 MiB).
- `diff`: `algorithm` (`absdiff` or `xor`), `pixel_threshold`,
  `min_component_pixels`, `region_padding`, `idle_changed_ratio`, and
  `grayscale`.
- `ocr`, `embeddings`: `enabled` (OCR), `provider` (`local` default, `http`,
  `custom`, or a models.dev provider id), `model_id`, `model`, `threads`,
  `endpoint`, `api_key_env`, timeouts, and bounded retries. `model_id` is the
  catalog id for the local provider. `model` is the remote model id for
  remote providers. `threads` is the local thread count (default 2).
  `validate_local_models` rejects a `local` provider with an unknown
  `model_id` and `threads` below 1. Built-in provider ids, API-key env vars,
  default models, and model capabilities come from models.dev metadata. The
  bundled snapshot works offline; refreshed metadata is cached under
  `<data_dir>/models_dev/`. `http` and `custom` keep the configured endpoint.
- `vector_store`: `enabled`, endpoint, API key env, model and collection
  settings, timeouts, and bounded retries.
  `vector_store.adapter` is `local` (default, JSONL under the data directory) or
  `http` (configured endpoint).
- `database`: PostgreSQL `uri` (or env override, default env var
  `DATABASE_URL`), schema, pool size, and connect timeout.
- `llm`: `provider` (`http` default, `custom`, or a models.dev provider id),
  `endpoint` (custom provider only), `api_key_env`, `model`, timeout, retries,
  max tokens, and temperature. Built-in LLM providers and default models come
  from models.dev metadata. Legacy configs without `llm.provider` keep `http`.
- `project_tracking`: enable flags, thresholds, schedule, and predefined
  project rules.
- `summaries`: hourly, daily, and weekly enable flags and cron expressions,
  `timezone_offset_minutes`, `include_ocr_text`, `include_diff_regions`,
  `curation_enabled`, `max_runs`, and `max_context_chars`.
- `memory`: `enabled`, `interval_secs`, `lookback_days`, `min_runs`, and
  `min_confidence`. This job only writes advisory `memory_insight` events.
- `capture_descriptions`: enable flag, interval, batch size, and lookback.
- `chat`: enabled, top_k, context limit, citation flag, and allowed local and
  MCP tools. Mutating tools run only when their name matches `allowed_tools`.
- `mcp`: `enabled`, `allow_https_only`, `timeout_ms`, and optional HTTPS servers
  with API-key env var names.
- `web_search`: `enabled`, `provider` (`brave`, `tavily`, or `custom`),
  `endpoint`, `api_key_env`, `timeout_ms`, and `max_results`. Disabled by
  default. The tool sends only sanitized query text.
- `gui_settings`: UI preferences and quick capture presets.

Environment overrides:

- `HYPRRECAL_CONFIG`: config path.
- `HYPRRECAL_DATA_DIR`: data directory (default `~/.local/share/hyprrecal`).
- `HYPRRECAL_HYPR_SOCKET`: explicit Hyprland IPC socket.
- `DATABASE_URL`: database URI override.
- API key environment names: `HYPRRECAL_OCR_API_KEY`,
  `HYPRRECAL_EMBEDDING_API_KEY`, `HYPRRECAL_VECTOR_API_KEY`,
  `HYPRRECAL_LLM_API_KEY`, and `HYPRRECAL_WEB_SEARCH_API_KEY` for custom URLs
  and HTTP adapters. Built-in provider env vars come from models.dev provider
  metadata (for example `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`,
  `GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `MISTRAL_API_KEY`, `COHERE_API_KEY`,
  `XAI_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`, `FIREWORKS_API_KEY`,
  `TOGETHER_API_KEY`, and `CEREBRAS_API_KEY`). Each MCP server also has a key
  environment name.

Provider and model metadata comes from `https://models.dev` (MIT licensed).
The bundled offline snapshot lives in
`apps/desktop-native/assets/models_dev_seed.jsonl.gz` with its license in
`assets/models_dev.LICENSE`. `scripts/update-models-dev.py` regenerates the
snapshot. `apps/desktop-native/src/daemon/models_dev.rs` parses the bundled snapshot and
schema. `apps/desktop-native/src/adapters/metadata.rs` implements the
`ModelMetadata` port. It loads cached files under `<data_dir>/models_dev/` and
refreshes them over HTTPS.

The shared provider registry lives in
`apps/desktop-native/src/daemon/providers.rs`. It resolves provider choices,
base URL templates, auth headers, wire formats, request builders, and response
parsers for OCR, embeddings, and LLM from models.dev metadata. Built-in
providers use their models.dev base URL and ignore `endpoint`. `http` and its
alias `custom` use the configured `endpoint`. The registry translates
OpenAI-compatible chat and embeddings, Anthropic Messages, Gemini
`generateContent`, Mistral OCR, and custom HTTP contracts to the internal
OpenAI-shaped chat contract. Config load and save normalize `custom` to `http`
and fill empty provider ids with `local` for OCR and embeddings or `http` for
the LLM. `voyage` and `jina` are not in models.dev. Use Custom URL for them.

Validate the config at startup. Give clear errors. Never log or export secret
values.

The daemon evaluates skip rules before capture and again before network
operations.

Default skip categories:

- Video players: mpv, vlc, totem, celluloid, xffplay, and iina.
- Games and launchers: steam, lutris, heroic, bottles, games, emulators,
  retroarch, dolphin, and rpcs3.
- Privacy-sensitive: password managers (1Password, Bitwarden, KeePass,
  KeePassXC), secret managers, and windows with `password`, `secret`, or `vault`
  in the class or title.
- Fullscreen windows: skipped at the capture phase when `skip_fullscreen` is
  true.
- User-defined: class and title regex rules, workspace rules, and per-rule
  flags. Each rule can disable capture, OCR, embedding, and LLM context
  independently.

## Storage and retention

Data directory contents:

- `leveldb/`: append-only event log keyed
  `log/<utc-ms>/<seq>/<event_type>` plus `meta/sequence`. Event types include
  `daemon_start`, `daemon_stop`, `daemon_error`, `focus_observation`,
  `focus_unavailable`, `capture_skipped`, `frame`, `diff_result`, `idle`,
  `capture_manifest`, `capture_run`, `capture_processed`, `capture_curation`,
  `capture_deleted`, `work_dropped`, `ocr_result`, `embedding`,
  `project_inference`, `summary`, `memory_insight`, `capture_description`,
  `retention_prune`, `postgres_error`, `inference_error`, `api_call`, and
  `model_download_started`, `model_download_completed`,
  `model_download_failed`, `model_deleted`. The log
  also has `*_error` records.
- `ipc.sock` and `daemon.pid`: local daemon IPC and pid.
- `models/<model_id>/`: installed local model files with an `install.json`
  manifest. The daemon verified the hashes at download. The ONNX Runtime
  entry stores the extracted `libonnxruntime.so`. `models/state.json` records
  the active download. `models/.staging/` holds in-progress downloads. The
  daemon deletes that directory on reset, failure, or cancel.
- `crops/<run_id>/NNN.png`: cropped changed regions in `cropped_diff`,
  `curated`, and `full_frame` modes.
- `frames/<run_id>.png`: original screenshots in `curated` and `full_frame`
  modes. Summaries can delete curated originals and write `capture_deleted`
  tombstones.
- `models_dev/index.json` and `models_dev/providers/<provider_id>.json`:
  refreshed models.dev provider index and shards cached under the data
  directory. The app prefers valid cached files over the bundled snapshot.
- `vectors/<collection>.jsonl`: local vector records when the local adapter is
  enabled.
- `notes.json`: GUI notes, versioned on save, with an archive flag that hides
  archived notes from chat tools. `capture_descriptions.json`: editable capture
  descriptions. `chat_sessions.json`: saved conversations with titles, updated
  times, archive flags, and messages. `chat_history.json`: active transcript
  copy kept for backward compatibility, bounded to 200 messages in model
  context.

Retention cleanup runs every 15 minutes and at startup. It deletes events older than
`privacy.retention_days` from LevelDB in bounded batches. It also deletes
expired crop directories, frame files, and local vector records. Crops expire
after `privacy.crop_ttl_hours` (or `retention_days` when smaller). Artifacts
have capture-run timestamp sidecars (`.captured_at` and `<frame>.captured_at`).
The daemon expires them by the recorded time, not the file modification time.
Old artifacts without sidecars use the modification time. `off` and `hash_only`
store no image files. Metadata and hashes still have timestamps.

## Local OCR and embedding models

The build always includes local OCR and local embeddings. They are not a
Cargo feature. The binary bundles no model weights. The daemon downloads the
ONNX Runtime dylib and the model files on demand.

- The static catalog in `apps/desktop-native/src/daemon/models.rs` shows the
  URL, sha256, byte size, and resource notes for every file. Resource notes
  cover storage, peak RAM, CPU threads, GPU use, and a quality note.
- `apps/desktop-native/src/daemon/model_manager.rs` runs one download at a
  time through the `ModelRepository` port. It owns concurrency, cancellation,
  and milestone events.
- `apps/desktop-native/src/adapters/model_repository.rs` stages the fetch,
  verifies the sha256, and installs atomically. Downloads come only from HTTPS
  hosts on the approved list (huggingface.co, github.com, and their CDN
  redirect hosts). The ONNX Runtime entry downloads a release tarball. The
  adapter extracts `libonnxruntime.so` from it.
- `apps/desktop-native/src/adapters/model_store.rs` owns the `models/`
  layout. The readiness check is cheap: it compares file sizes, not hashes.
  The adapter verifies hashes once at download.
- The composition root in `apps/desktop-native/src/composition.rs` wires both
  provider paths once. The routing adapters in
  `apps/desktop-native/src/adapters/provider.rs` read `ocr.provider` and
  `embeddings.provider` from the live config on every call. A reload can flip
  local, custom, or a built-in provider, change `model_id`, `model`, or
  `threads` without a restart.
  When a local model is missing, the adapter reports
  itself disabled. The pipeline then treats the run as complete instead of a
  failure on every capture.
- One ONNX Runtime environment exists per process. OCR sessions and fastembed
  share it through `local_embeddings::ort_environment`.
- The Settings page shows one card for the selected model in each local
  section. OCR models appear in the OCR section and embedding models appear in
  the embeddings section when that provider is local. Each section has a local
  model dropdown. Remote sections show a
  models.dev model dropdown with a Fetch models button. The dropdown merges
  cached or bundled models.dev models with the current model id and shows the
  selected model's context, output or dimensions, vision, tools, and status
  metadata. A manual model field stays under Additional fields. Choosing a
  built-in provider applies its default API-key env var, model, and embedding
  dimensions from models.dev metadata. The section loads cached or bundled
  metadata off the UI thread; Fetch models refreshes that provider's shard
  from `https://models.dev` over HTTPS and keeps cached or bundled models when
  offline. Models & runtime also has a Provider catalog row with a Refresh
  catalog button for the models.dev provider index. The shared ONNX Runtime
  card appears in the Local runtime section. Each card shows measured disk
  use, estimated RAM, CPU threads, GPU note, and quality note, plus a Download,
  Cancel, or Delete button. Actions go through `POST /models`. When the daemon
  is down, the GUI measures the `models/` directory itself.
- `ocr_result` and `embedding` events record the model id that produced them.

## PostgreSQL and migrations

- Forward-only SQL migrations live in `apps/desktop-native/migrations/`. Apply them with
  `hyprrecal-daemon migrate-db` or automatically at daemon startup when the
  database is set.
- Use parameterized queries only. Use JSONB for structured evidence. Use real
  columns for queryable fields. Add indexes by time and status.
- Database failures must not block capture. LevelDB stays the local source of
  truth. The daemon logs errors as events.
- Never put database credentials in arguments, logs, or source files.

## LLM jobs, chat, and MCP

- Jobs are scheduled and bounded. Each job records a timestamped event with the
  model and evidence context. Project inference stores confidence and acceptance
  against `project_tracking.threshold`. It does not create or rename projects.
  Hourly, daily, and weekly summaries aggregate time-backed evidence in bounded
  activity groups. Custom summaries use the same pipeline.
- Summary-driven curation applies only to run ids included in the prompt and
  only in `curated` mode with `summaries.curation_enabled`. It verifies that
  paths stay inside `frames/`, writes `capture_deleted` tombstones, and logs a
  `capture_curation` outcome for every decision.
- Memory insights use bounded heuristics over recent captures and summaries.
  They write `memory_insight` events with confidence, evidence run ids, and
  suggestions. They are advisory only and never change config, projects, notes,
  or capture behavior.
- Remote OCR, embedding, and LLM calls use the shared provider registry for
  request building and response parsing. Daemon adapters and GUI chat use the
  same wire formats. Provider requests read the API key from the env var named
  by `api_key_env`. Models.dev metadata refreshes fetch only public JSON from
  `https://models.dev` over HTTPS with a host allowlist, no redirects, and a
  bounded response size. Refreshes never send API keys. Refreshes never save
  or log key values.
- Chat uses a bounded number of tool rounds. Local tools are
  `read_note`, `update_note`, `search_captures`, `get_capture`,
  `list_summaries`, `list_projects`, `memory_insights`, `vector_query`, and
  `web_search` when enabled. Each tool must match `chat.allowed_tools`. MCP
  tools must use HTTPS by default. You can disable HTTPS-only mode for local
  testing only with `mcp.allow_https_only = false`. MCP tools must match
  `chat.allowed_tools`, obey timeouts, avoid cross-host redirects, and have
  bounded result sizes. Never send secrets or raw skipped-window content to the
  model. `web_search` sends only a sanitized query.
- The daemon exposes a stdio MCP server (`hyprrecal-daemon mcp-server`). It is
  read-only and exposes capture search, capture detail, summaries, projects,
  memory insights, and vector query. It reads the daemon IPC snapshot or the
  LevelDB tail and honors tombstones.
- Show chat tool calls, results, sources, and confidence in structured UI
  components. Do not show raw JSON text.

## Desktop app (Rust-native NSH)

`apps/desktop-native` is the only desktop app. One binary contains the NSH GUI
and an embedded daemon. The daemon starts automatically when no external daemon
runs. Set `HYPRRECAL_NO_EMBEDDED_DAEMON=1` to disable autostart. Do not add a
webview.

Runtime modes are embedded (the default desktop app process), external or
service (the headless `hyprrecal-daemon run` command under a supervisor), and
one-shot CLI commands (`check`, `query`, `summarize`, `migrate-db`,
`reload-config`, and `mcp-server`). The embedded daemon reloads in-process. An
external daemon reloads on SIGUSR2.

- Use `nsh-core` and `nsh-base` components. Keep the UI lightweight. Avoid heavy
  state or JavaScript bundles, large fonts, and unbounded data in memory. Follow
  the NSH skills and rules below.
- Keep pages structured. Show records, config, chat tools, health, and audits
  with cards, tables, badges, meters, tabs, and typed form fields. Do not show
  raw JSON or event payloads, or plain text logs in the UI.
- Primary navigation has seven items in order: Timeline (default), Dashboard,
  Projects, Summaries, Copilot, Privacy / Data, and Settings. Secondary tabs
  use the shared `Tabs` component: Projects (`Inferred projects`, `Tracking
  rules`), Summaries (`Summary events`, `Memory insights`, `Summary schedule`),
  Copilot (`Chat`, `Notes`), Privacy / Data (`Privacy & retention`, `Skip
  audit`, `Local data`), and Settings (`Capture & diff`, `Models & runtime`,
  `Automations`, `Integrations`, `Desktop & daemon`). Each page opens on its
  first tab. Tab bars scroll horizontally and support arrow keys, visible focus,
  and accessible role and name.
- Every setting has one owner. Project tracking rules live only in Projects →
  Tracking rules. Summary schedules and curation live only in Summaries →
  Summary schedule. Privacy, retention, skip rules, allow rules, and skip audit
  live only in Privacy / Data. Settings → Automations shows capture descriptions,
  memory pattern parameters, and links to the Project and Summary owners.
  Settings → Models & runtime holds the LLM, OCR, embeddings, and vector-store
  settings. OCR, embeddings, and LLM each have a provider dropdown: local
  models for OCR and embeddings, models.dev built-in providers, or Custom URL.
  Built-in providers show their API-key env var and model dropdown. Custom URL
  adds the endpoint field. Local providers show the local model dropdown and
  card. Optional fields stay collapsed under Additional fields. A model
  dropdown lists cached or bundled models.dev models plus the current model id.
  A Fetch models button refreshes the provider shard from models.dev, and a
  Refresh catalog button refreshes the provider index; both run off the UI
  thread and keep cached or bundled metadata when offline. Settings keeps its
  heading, status banner, config note, and Save config, Reload, and Refresh
  snapshot row above the tabs. The app edits the real `config.json` with
  validation and secret hiding.
- Timeline has a dominant screenshot stage, one expandable activity section,
  and a selectable 24-hour time bar at the bottom. The screenshot stage header
  holds previous/next day controls and a jump-to-date field. A collapsible
  capture history lists captures for the selected day. The capture history has
  filters for app class, project, status, changed regions, and bounded OCR
  search through the `search_captures` path. Status values are `captured`,
  `idle`, `skipped`, and `pending`. The stage
  shows the selected run's full screenshot with changed-region overlay blocks.
  Hover or focus a region block to blur the background and show that region's
  extracted OCR text and capture details. If the full screenshot was not
  retained, map retained regions on the original frame geometry and show a
  retention notice. Do not show a crop as a separate fallback image.
- Growth lists are bounded and explicit. Projects and Summaries use virtualized
  lists with search, filters, and Load more controls. Copilot Chat keeps saved
  conversation sessions with a virtualized session list, search, older-message
  paging, archive, confirmed delete, and a Clear action that clears only the
  active session. Copilot Notes replaces the fixed 100-item slice with a
  virtualized incremental list, search by title or content, project and updated
  date filters, archive, and confirmed delete. Deleted and archived notes are
  excluded from chat tool results.
- Backend modules in `apps/desktop-native/src/backend/` read IPC snapshots and
  local config, notes, and capture artifacts. They also run chat tools. Keep
  blocking file I/O off the UI thread.
- Use Wayland-compatible behavior and a minimum usable window size. Do not use
  X11-only assumptions. Below 760 px width, the sidebar hides, navigation moves
  to a compact header strip, and pages reflow. Tables and navigation scroll
  horizontally. The Timeline stage refits after each resize. In short windows
  the Timeline keeps its time bar pinned and scrolls the stage.

### NSH skills and rules

The NSH skills are local tools, not repository content (`.agents/` is ignored by
git). Before NSH work, read `.agents/skills/nsh/SKILL.md` and
`.agents/skills/nsh-design-guides/SKILL.md`. Then read the pages they name for
the task. For Rust mode, read `rust.md`, `rust-ui.md`, and `rust-testing.md`.
Read the Design Guides first when the change has a visible surface. If the
skills are absent, fetch `https://nsh.dev/docs/design-guides.md` and
`https://nsh.dev/docs/coding-guides.md`. Element docs are at
`https://nsh.dev/elements/{name}.md`.

The full guides are authoritative. These rules are the minimum:

- Never invent an API. Look it up in the crate source (Rust) or `.nsh/types`
  (TSX) and its docs before you use it. Never silence a type with `as any`,
  `as never`, or `@ts-ignore`.
- Components run once. Only bindings that read a changed signal run again. In
  Rust, pass closures or signals where a value must stay current
  (`text(move || format!("{}", count.get()))`). In TSX, read props and signals
  in JSX or a closure. Never destructure props.
- One owner per state. Page drafts belong to that page. Shared state is a store
  with private signals.
- Presentation code uses theme tokens only (`theme().primary` in Rust,
  `bg-primary` in TSX). Do not use raw hex, RGBA, HSLA, or palette classes. Add
  a missing role to the theme first.
- Build the app's `ui` layer over `nsh/base` with variants, sizes, states, and
  slots. Do not use colors or radii as variants. Features import `ui`, never
  controls from `nsh/base`, and never restyle controls per screen.
- Use the semantic component that exists: `Button`, `Menu`, `Popover`, `Sheet`,
  `Dialog`, `Select`, `Tabs`, `DataTable`, `TextView` (Markdown), `Plot`
  (charts), and `List`. Do not rebuild them from views or write parsers by hand.
- Use a virtualized `List` by default for collections that can grow. Use `Scroll`
  plus `Each` only for small, bounded content. Keep per-row state in data keyed
  by id. Never create a signal inside a row.
- Write each screen's motion inventory before its code. Use the Design Guides'
  motion tools and tokens. Honor reduced motion.
- Accessibility and keyboard are required. Every action must work by keyboard
  with visible focus. Every control must have a role and a name.
- Icons are SVG from one family through the `ui` `Icon`. Never use text glyphs
  or emoji in GUI targets.
- Verify with the skill's loop: `nsh check`, `nsh build`, `nsh test`, and
  `nsh run` or screenshots for anything visible. Headless tests prove behavior,
  not looks. Run the Design Guides' Finishing and Design review checklists in
  light and dark.

## Known gaps

- No todo store or todo page exists. The agent has no todo tools.
- Project inference is advisory and read-only. There are no project mutation
  actions.
- Local mutation permission uses `chat.allowed_tools`. There is no per-action
  approval dialog.
- The exposed MCP server is read-only.
- Memory patterns are heuristics, not trained models.
- Live integration tests against real PostgreSQL, vector, LLM, search, MCP,
  and models.dev metadata endpoints are not in CI. Local test doubles cover
  parsing, caching, URL guards, and client behavior.

## Development conventions

- Rust: run commands in `apps/desktop-native/`. Format with `cargo fmt --all`.
  Lint with `cargo clippy --all-targets --all-features -- -D warnings`. Test with
  `cargo test --tests`. Use `cargo check --all-targets` for fast type and borrow
  feedback while you edit. Check the headless daemon in a separate target dir so
  the headless feature set does not invalidate the GUI build cache:
  `CARGO_TARGET_DIR=target/headless cargo clippy --no-default-features --lib --bin hyprrecal-daemon -- -D warnings`,
  `CARGO_TARGET_DIR=target/headless cargo test --no-default-features --lib`, and
  `CARGO_TARGET_DIR=target/headless cargo build --no-default-features --bin hyprrecal-daemon`.
  Do not run parallel cargo builds of the same target.
- SQL: one forward migration per change. Do not make destructive data changes
  without an explicit migration note.
- Errors: use typed errors with context. Log at boundaries, not in every helper.
  Never log secrets.
- Tests: use deterministic unit tests for diff and connected component labeling,
  skip rules, config parsing, retention pruning, time-window queries, and focused
  capture arguments. Use integration tests with temporary directories and
  LevelDB. UI tests must render every page and assert that no raw JSON dumps
  appear.
- Benchmarks: keep capture and diff latency and memory bounded. Justify
  regressions that materially increase resource use.
- Documentation: keep `README.md`, `apps/desktop-native/README.md`, and this
  file accurate when behavior, config keys, schema, or privacy semantics change.
  Write documentation in ASD-STE100 style. Use short sentences, active voice,
  and one instruction per sentence.
- Packaging: `./scripts/package.sh` makes the single-binary app in `dist/`.
  `./scripts/install.sh --user` installs it. After packaging changes, verify the
  packaged binary with an isolated config and data directory, embedded daemon
  start, and clean SIGTERM exit.

## Definition of done

A change is done only when:

1. The behavior matches this document and does not violate skip or privacy
   rules.
2. The data written is rich, time-backed, and queryable.
3. Measure or reason about the resource impact. Keep it minimal. Remove unused
   code, dependencies, and stale comments. Do not hide them.
4. The smallest relevant checks pass: format, lint (`-D warnings`), targeted
   tests, and `nsh check .` for desktop-native UI changes.
5. UI changes use fitting NSH components, structured rendering, and Hyprland and
   Wayland constraints.
6. Secrets are never committed or logged.
