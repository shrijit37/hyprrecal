# HyprRecal

HyprRecal is a screen memory and work copilot for Hyprland. It is local-first
and lightweight.

The Rust daemon watches the focused Hyprland window. It captures screenshots on
a fixed interval or from Hyprland focus events. It detects visual changes and
stores time-backed records with window context. The native desktop app shows
the records. The app can also run the daemon in the same process.

## What this repository contains

- `apps/desktop-native/`: the single Rust crate. It has one workspace and one
  lockfile. It builds two entry points:
  - `hyprrecal-desktop-native`: the Rust-native Native Shell (NSH) desktop app.
    It has no webview. One binary contains the GUI and an embedded daemon.
  - `hyprrecal-daemon`: the headless CLI. Build it with
    `--no-default-features --bin hyprrecal-daemon`. It has no NSH or GUI
    dependencies.
- `scripts/`: scripts for development, start, package, and install.
- `AGENTS.md`: the architecture, privacy rules, and development conventions for
  coding agents.

The daemon core is the `apps/desktop-native/src/daemon/` module tree. It does
focus inference, capture, change detection, OCR, embeddings, jobs, summaries,
memory insights, project inference, curation, and shared copilot tools. It
defines ports for the event log, artifacts, capture, model repository,
metadata, outbound inference, and PostgreSQL. The implementations live in
`apps/desktop-native/src/adapters/`: the LevelDB event log, the filesystem,
screenshot capture, config store, model repository, models.dev metadata, the
local vector store, the stdio MCP server, the HTTPS MCP client, and the HTTP
and PostgreSQL clients. The composition root in
`apps/desktop-native/src/composition.rs` wires adapters into the daemon. The
adapters also serve the local IPC socket and own process and lock files. The
`gui` feature is on by default and adds the NSH GUI. The `daemon` module never
imports `adapters`, `backend`, `ui`, or `composition`. The `ui` module reads
data and config through `backend`. `tests/architecture.rs` enforces these
rules.

## Status

HyprRecal is early but runnable.

### Implemented and working

- Focus observation for Hyprland: class, title, workspace, monitor, pid,
  fullscreen state, geometry, process name, browser tab, and terminal context.
- Default skip rules for video players, games, password managers, secret
  managers, and fullscreen windows. The daemon also supports user regex and
  workspace rules.
- Capture modes: `capture.mode = "interval"` (default) uses
  `capture.interval_secs`. `capture.mode = "smart"` listens to Hyprland focus
  events, applies `smart_min_interval_secs`, and uses
  `smart_max_interval_secs` as a heartbeat.
- Change detection: grayscale, XOR or absolute difference, connected-component
  regions, and an idle threshold. An unchanged frame hash skips diff work, and
  OCR results are cached by crop hash.
- Focused-window capture: when `capture.capture_focused_window` is true, `grim`
  uses the focused window geometry (`-g`). If geometry is missing, the daemon
  skips the run. Other screenshot commands use their set behavior.
- Idle debounce: after an idle frame, the next capture delay is the larger of
  `capture.interval_secs` and `capture.idle_debounce_secs`.
- Canonical capture records: each capture writes a `capture_manifest` with the
  focus, window context, original image metadata, crop links, and diff stats.
  OCR and embeddings join by `run_id`. Tombstones hide deleted originals.
- Local append-only LevelDB event log with timestamps. A local Unix-socket
  snapshot endpoint serves the GUI, and `POST /summary` accepts custom summary
  triggers.
- Retention modes: `off`, `hash_only`, `cropped_diff` (default, crop PNGs only),
  `curated` (originals kept until a summary deletes them), and `full_frame`
  (explicit full screenshots in `frames/`).
- Retention cleanup: every 15 minutes and at startup, the daemon deletes expired
  events, crop directories, frame files, and local vector records. Crops use
  `privacy.crop_ttl_hours` (default 3). Cleanup uses recorded capture times, not
  file modification times.
- Summaries: cron-like hourly, daily, and weekly schedules plus custom triggers.
  Summaries group captures by activity and, in `curated` mode, apply bounded
  keep or delete decisions only for run ids included in the prompt.
- Local vector store: the default `vector_store.adapter = "local"` keeps bounded
  JSONL records under the data directory. The `http` adapter uses a configured
  endpoint.
- Memory insights: an optional advisory job writes `memory_insight` events for
  patterns such as rabbit holes, context switching, and late-night activity.
  It never changes config, projects, or notes.
- Rust-native NSH desktop app with structured native components (cards, tables,
  badges, meters, and forms). It does not show raw JSON dumps. Below 760 px
  width, navigation compacts into a header strip and pages reflow. In short
  windows the Timeline keeps its time bar pinned and scrolls the stage. One
  embedded daemon process:
  - Timeline is the default landing page and first primary item. Dashboard:
    live snapshot and health, today's timeline, idle ratio, and skipped
    windows. Projects (`Inferred projects`, `Tracking rules`), Summaries
    (`Summary events`, `Memory insights`, `Summary schedule`), Copilot (`Chat`,
    `Notes`), Privacy / Data (`Privacy & retention`, `Skip audit`,
    `Local data`), and Settings (`Capture & diff`, `Models & runtime`,
    `Automations`, `Integrations`, `Desktop & daemon`) use shared in-page tabs
    with arrow-key navigation, visible focus, and accessible names.
  - Timeline: selectable 24-hour activity bar with status blocks, keyboard
    selection, and hover or focus tooltips. The stage header has previous/next
    day controls and a jump-to-date field. A collapsible capture history lists
    captures for the selected day with app, project, status, changed-region,
    and bounded OCR filters. The screenshot stage shows the selected run's full
    screenshot and draws changed regions as overlay blocks. Hover or focus a
    region block to blur the background and show that region's extracted OCR
    text and capture details. If the full screenshot was not retained, the stage
    maps retained regions on the original frame geometry and shows a retention
    notice. It does not show a crop as a separate fallback image. An Enlarge
    full screenshot control opens a retained full frame. One expandable
    activity section shows block status, run details, editable descriptions,
    and bounded events.
  - Projects: virtualized inferred projects with confidence and threshold
    meters, search, status filter, Load more, and tracking rules with save.
  - Summaries: virtualized summary cards with period, date range, and search
    filters; memory insights with confidence, date, and search filters grouped
    by evidence run; and the summary schedule form.
  - Copilot: Chat has structured tool-call and tool-result cards, saved
    conversation sessions with search, archive, confirmed delete, older-message
    paging, and active-session Clear. Notes has a virtualized list with search,
    project and updated date filters, archive, confirmed delete, and an editor
    (`notes.json`). Archived and deleted notes are excluded from chat tools.
  - Settings: typed controls bound to the real `config.json`. The page validates
    values, keeps redacted secrets, and signals a daemon reload. Tabs hold
    Capture & diff, Models & runtime, Automations (capture descriptions, memory
    patterns, and links to the Projects and Summaries owners), Integrations,
    and Desktop & daemon. Models & runtime holds LLM, OCR, embeddings, and the
    vector store. OCR, embeddings, and LLM each have a provider dropdown with
    local models (OCR and embeddings), models.dev built-in providers, or Custom
    URL. A built-in provider applies its default API-key env var, model, and
    embedding dimensions from models.dev metadata. The model dropdown merges
    cached or bundled models.dev models with the current model id and shows
    selected-model metadata. Fetch models refreshes the provider shard from
    models.dev and Refresh catalog refreshes the provider index; both run off
    the UI thread and fall back to cached or bundled metadata offline. Custom
    URL adds the endpoint field. Optional fields stay collapsed under
    Additional fields. A local provider shows the local model dropdown and
    thread controls. When the provider is local, the OCR section shows its OCR model
    card and the embeddings section shows its selected embedding model card. A
    model dropdown in each local section selects the one card shown below it. A
    Local runtime section shows the shared ONNX Runtime card. Each card shows
    measured storage, RAM, CPU, GPU, and quality notes with Download, Cancel,
    and Delete buttons.
  - Privacy / Data: privacy and retention controls, rule cards, skip audit
    grouped by reason, and local data export plus confirmed log delete. These
    settings are not duplicated in Settings.
- Local OCR and embeddings: models run on this device through the ONNX
  Runtime. The app downloads models from HTTPS sources on the approved list,
  verifies
  sha256, and installs them under `models/`. The catalog records storage,
  RAM, CPU, GPU, and quality notes per model. The binary has no model files.
- External MCP client over HTTPS and an exposed read-only stdio MCP server for
  capture search, capture detail, summaries, projects, memory insights, and
  vector query.
- CLI commands: `run`, `check`, `reload-config`, `migrate-db`, `gui-schema`,
  `init-config`, `query`, `summarize`, and `mcp-server`.
- Tests: daemon unit and integration tests, and native headless UI tests. The
  same crate tests the GUI profile and the headless daemon profile.

### Implemented but needs endpoints or credentials

- Remote OCR, embeddings, and LLM: the local provider runs on this device and
  needs no endpoint or key. Select a models.dev built-in provider such as
  OpenAI, Anthropic, Google Gemini, OpenRouter, Mistral, or Cohere, or select
  Custom URL and set the endpoint. Built-in providers use the models.dev base
  URL and metadata. The Settings model dropdown uses cached or bundled
  models.dev metadata immediately and refreshes provider shards and the
  provider index on request over HTTPS, keeping offline metadata as fallback.
- PostgreSQL persistence: forward-only embedded migrations
  (`apps/desktop-native/migrations/`, `hyprrecal-daemon migrate-db`), an idempotent schema
  with a `runs` table and indexes, and a bounded background writer through the
  `psql` client.
- LLM project tracking, summaries with curation, and AI capture
  descriptions.
- Chat and local tools: notes, capture search, summaries, projects, memory
  insights, and vector search. Mutating local tools depend on
  `chat.allowed_tools`.
- Web search: disabled by default. Enable `web_search` and select Brave, Tavily,
  or a custom JSON endpoint. The tool sends only a bounded query text.
- MCP HTTPS client and read-only MCP stdio server.

### Not included yet

- Todo management: there is no todo store or todo page, so the agent has no todo
  tools.
- Project mutation actions: project inference is advisory and read-only. There
  are no actions that create, rename, or confirm projects.
- Action confirmation prompts: local mutation permission comes from
  `chat.allowed_tools`. There is no per-action approval dialog.
- MCP server mutation tools: the exposed MCP server is read-only.
- Full learning memory: memory insights use bounded heuristics over captures and
  summaries. They do not train a model.
- Live integration tests against real PostgreSQL, vector, LLM, search, and MCP
  endpoints. These need credentials. Local test doubles cover parsing and client
  behavior.
- Rich screenshot annotation beyond the screenshot viewer.
- Code signing and store distribution. Local packaging works with
  `scripts/package.sh`.

## Requirements

- Linux with Hyprland (Wayland).
- Rust toolchain (`cargo`).
- `grim` for screenshots.
- Python 3 for the development scripts.
- The `nsh` CLI for `scripts/start.sh`, `nsh check`, and packaging. You can use
  `cargo run` without `nsh`.
- PostgreSQL `psql` client for PostgreSQL persistence (optional).
- Linux GUI build dependencies: `pkg-config`, GTK 4 development files, Pango
  development files, and Fontconfig development files. On Debian or Ubuntu:

  ```bash
  sudo apt install pkg-config libgtk-4-dev libpango1.0-dev libfontconfig-dev
  ```

## Quick start (development)

Build and run the native app with its embedded daemon:

```bash
./scripts/start.sh
```

Options:

```bash
./scripts/start.sh --interval 10
./scripts/start.sh --rebuild
./scripts/start.sh --release
```

The script uses `.dev/` for the development config and data. Set
`HYPRRECAL_DEV_DIR` to use a different directory. Set
`HYPRRECAL_NO_EMBEDDED_DAEMON=1` to use an external daemon.

## Run the components manually

Run all commands from `apps/desktop-native`:

```bash
cd apps/desktop-native
```

Headless daemon:

```bash
cargo run --no-default-features --bin hyprrecal-daemon -- run
```

Trigger a custom summary for a running daemon:

```bash
cargo run --no-default-features --bin hyprrecal-daemon -- summarize --minutes 30 --reason break
```

Run the read-only MCP stdio server:

```bash
cargo run --no-default-features --bin hyprrecal-daemon -- mcp-server
```

Native app:

```bash
cargo run
# or
nsh run .
```

Use `cargo run -- --print-default-config` to print a default config document.
Use `cargo build --no-default-features --bin hyprrecal-daemon` to build the
headless daemon without the GUI dependencies.

## Runtime modes

- Embedded: the native app runs the daemon in its own process. This is the
  default. The app starts the daemon when no external daemon runs.
- External: start `hyprrecal-daemon run` directly or under a process supervisor
  such as a systemd user service. Start the app with
  `HYPRRECAL_NO_EMBEDDED_DAEMON=1`. The app reads the daemon IPC socket. The
  daemon reloads on SIGUSR2 (`hyprrecal-daemon reload-config`).
- One-shot: CLI commands such as `check`, `query`, `summarize`, `migrate-db`,
  and `mcp-server` read config, data, or a running daemon and then exit.

## Configuration

Default config path: `~/.config/hyprrecal/config.json` (or
`HYPRRECAL_CONFIG`).

The Settings page edits the real config file. It validates the values and hides
secrets. It keeps the stored database URI unless you replace it. A running
daemon reloads the config. The embedded app delivers the reload in-process. An
external daemon receives SIGUSR2 (`hyprrecal-daemon reload-config`). If the
config is invalid, the daemon rejects it and keeps the previous config active.

Key groups: `daemon`, `capture`, `privacy`, `diff`, `ocr`, `embeddings`,
`vector_store`, `database`, `llm`, `project_tracking`, `summaries`, `memory`,
`capture_descriptions`, `chat`, `mcp`, `web_search`, and `gui_settings`. See
`apps/desktop-native/src/daemon/config.rs` and `AGENTS.md` for details.

Important settings:

- `capture.mode`: `interval` or `smart`.
- `capture.smart_min_interval_secs` and `capture.smart_max_interval_secs`.
- `ocr.provider` and `embeddings.provider`: `local` (default), `http`, `custom`
  (alias for `http`), or a models.dev provider id such as `openai`, `google`,
  `mistral`, `anthropic`, or `cohere`. Built-in provider choices, default
  models, API-key env vars, and model capabilities come from models.dev
  metadata. `voyage` and `jina` are not in models.dev. Use Custom URL for them.
- `llm.provider`: `http` (default), `custom` (alias for `http`), or a
  models.dev provider id such as `openai`, `anthropic`, `google`, `openrouter`,
  `xai`, `deepseek`, `groq`, `mistral`, `together`, `fireworks-ai`, or
  `cerebras`. Custom providers require `llm.endpoint`. Built-in providers
  ignore the stored endpoint.
- `ocr.model_id` and `embeddings.model_id`: the catalog id used by the local
  provider. For remote providers, `ocr.model`, `embeddings.model`, and
  `llm.model` hold the model id (the Settings model dropdown edits it).
  `ocr.threads` and `embeddings.threads` set local inference threads (default
  2). Built-in providers use the models.dev base URL and default model.
  Selecting one in Settings also sets its default API-key env var and, for
  embeddings, its default dimensions from the model metadata.
- `privacy.retention_mode`: `off`, `hash_only`, `cropped_diff`, `curated`, or
  `full_frame`.
- `privacy.crop_ttl_hours`: crop lifetime (default 3).
- `vector_store.adapter`: `local` (default) or `http`.
- `summaries.hourly_enabled`, `daily_enabled`, `weekly_enabled`, cron fields,
  `curation_enabled`, and context limits.
- `memory.enabled`, interval, lookback, minimum runs, and minimum confidence.
- `chat.allowed_tools`: exact tool names or prefix wildcards.
- `web_search.enabled`, `provider`, `endpoint`, `api_key_env`, timeout, and
  maximum results.

API keys come from environment variables named by each service's `api_key_env`
field. Custom URLs default to `HYPRRECAL_OCR_API_KEY`,
`HYPRRECAL_EMBEDDING_API_KEY`, `HYPRRECAL_VECTOR_API_KEY`,
`HYPRRECAL_LLM_API_KEY`, and `HYPRRECAL_WEB_SEARCH_API_KEY`. Built-in
provider env vars come from models.dev provider metadata (for example
`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY`,
`MISTRAL_API_KEY`, `COHERE_API_KEY`, `XAI_API_KEY`, `DEEPSEEK_API_KEY`,
`GROQ_API_KEY`, `FIREWORKS_API_KEY`, `TOGETHER_API_KEY`, and
`CEREBRAS_API_KEY`). The database URI resolves from `DATABASE_URL` first. Key
values are read from the environment at call time. They are not stored in
`config.json` or event logs.

## Local data

Default data directory: `~/.local/share/hyprrecal/` (or
`HYPRRECAL_DATA_DIR`).

- `leveldb/`: the event log with timestamps.
- `ipc.sock`: the daemon IPC socket. It is user-only. `GET /snapshot` is
  read-only and `POST /summary` accepts a custom summary trigger.
- `daemon.pid`: the daemon pid.
- `notes.json`: GUI notes.
- `crops/<run_id>/`: cropped diff PNGs (`cropped_diff` default, `curated`, and
  `full_frame`).
- `frames/<run_id>.png`: original screenshots in `curated` and `full_frame`
  modes. Summaries can delete curated originals and write tombstones.
- `vectors/<collection>.jsonl`: local vector records when the local adapter is
  enabled.
- `models_dev/index.json` and `models_dev/providers/<provider_id>.json`: cached
  models.dev provider index and shards refreshed over HTTPS. The app prefers
  them over the bundled snapshot.
- `models/<model_id>/`: downloaded model files with an `install.json`
  manifest. `models/state.json` tracks the active download.
- `capture_descriptions.json`: editable capture descriptions.
- `chat_sessions.json`: saved conversation sessions.
- `chat_history.json`: active transcript copy kept for compatibility, bounded
  to 200 messages in model context.

Retention cleanup removes expired events and artifacts according to
`privacy.retention_days` (default 30). Crops use `privacy.crop_ttl_hours`
(default 3).

## Install (local or user)

```bash
./scripts/install.sh --user
```

The script packages the app if needed (`scripts/package.sh`). It installs the
single binary as `~/.local/bin/hyprrecal-desktop`, plus a desktop entry,
AppStream metainfo, and icons. The app starts its embedded daemon when no
external daemon runs.

Options: `--system` (`/usr/local`, sudo), `--prefix <dir>`, `--uninstall`
(removes the binary and desktop entries but keeps config and data), and
`--dry-run`.

## Package (local release artifacts)

```bash
./scripts/package.sh
```

Artifacts go to `dist/`:

- `dist/HyprRecal/`: a self-contained Linux app directory (single binary,
  desktop entry, metainfo, and icons).
- `dist/HyprRecal.tar.gz`: a distributable tarball of the same directory.

## Privacy and safety model

- The daemon enforces skip rules before capture and before network work. It
  skips privacy-sensitive windows and categories by default.
- Storage is local-first by default. The default mode stores cropped diffs and
  metadata. `curated` keeps original images in `frames/` and lets summaries
  delete them. `full_frame` keeps full screenshots under the normal retention
  window.
- OCR and embeddings run fully on this device with the default `local`
  provider. Remote models.dev providers, custom URLs, LLM, web search, and MCP
  stay off until you select a provider, set its key env var, and set its enable
  flags. Models.dev metadata refreshes fetch only public JSON from
  `https://models.dev` over HTTPS with a host allowlist, no redirects, and a
  bounded response size. They never send API keys. Provider requests send only
  the configured API key to the selected provider and bound the response size.
  The daemon downloads local models only from allowlisted HTTPS hosts and
  verifies their sha256 hashes. Network calls are explicit and bounded:
  timeouts, retries, and payload limits. Capture never waits for network or
  database work.
- Web search sends only a bounded query text. It never forwards capture text or
  notes automatically.
- Secrets are never written to source files, config snapshots, or exports. The
  GUI hides secret values.

## Development checks

```bash
cd apps/desktop-native
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --tests
CARGO_TARGET_DIR=target/headless cargo clippy --no-default-features --lib --bin hyprrecal-daemon -- -D warnings
CARGO_TARGET_DIR=target/headless cargo test --no-default-features --lib
CARGO_TARGET_DIR=target/headless cargo build --no-default-features --bin hyprrecal-daemon
nsh check .
```

Run `cargo check --all-targets` while you edit. It reports type and borrow
errors without linking. The headless commands use their own target dir so they
do not invalidate the GUI build cache.

## License

The repository has no license file. Add one before public distribution.
