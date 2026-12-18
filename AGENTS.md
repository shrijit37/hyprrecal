# AGENTS.md

## Project

Hyprland-first, local-first screen memory and work copilot.

This project is a lightweight alternative to Pieces OS optimized for Hyprland.
The Rust daemon observes the focused Hyprland window, captures screenshots at a
configurable interval, detects visual changes, stores time-backed records, and
runs optional OCR / embedding / LLM / MCP jobs. A Rust-native desktop app
(Native Shell) embeds the daemon and exposes the data through native UI.

Core product intent:

- Infer what the user is working on from the focused window.
- Record rich, timestamped context instead of opaque screen snapshots.
- Turn that context into project tracking, summaries, search, and notes.
- Stay extremely light on CPU, memory, storage, and GPU.
- Treat Hyprland as a first-class platform, not an afterthought.

`AGENTS.md` is authoritative for coding agents. Read it before making changes.

## Non-negotiables

- Keep daemon and GUI ultra lightweight. Prefer event-driven code over polling;
  avoid busy loops and unnecessary allocations/copies.
- Hyprland first. Use native Hyprland interfaces where possible and degrade
  gracefully elsewhere.
- Local-first where practical. Network calls must be explicit, bounded,
  retryable, and never block the capture loop.
- All recorded data must be rich and time backed. Every observation,
  derivation, and job output has explicit timestamps and provenance.
- Never store full screenshots permanently unless the user explicitly enables
  it (`privacy.retention_mode = "full_frame"`). The default is cropped diffs
  plus metadata.
- Respect skip lists and privacy rules. Never infer, upload, OCR, embed, or
  summarize skipped windows.
- Secrets (API keys, database URIs, tokens) come from environment variables,
  never source files, config logs, or exported snapshots.
- Prefer boring, explicit code: small modules, clear invariants, typed
  boundaries, no hidden global state.
- Remove unused code and dependencies instead of hiding them with
  `#[allow(dead_code)]`. Do not silently narrow scope; if something is not
  implemented, leave a concrete TODO in code and mention it in the final reply.

## Repository layout

There is no root Cargo workspace. Each crate is built separately; the desktop
app depends on the daemon crate by path and links it into one binary.

```text
daemon/
  Cargo.toml, src/       Rust daemon library + `hyprrecal-daemon` CLI binary
  migrations/            Forward-only SQL migrations ({{schema}}.runs)
  tests/integration.rs   Daemon integration tests
apps/
  desktop-native/        Primary app: Rust-native NSH GUI, single binary
                         (includes embedded daemon; its own [workspace])
  desktop/               Legacy Tauri + React GUI (reference only, do not
                         extend for new features; may contain user work)
scripts/
  dev.sh                 Run daemon alone in the background
  start.sh               Run native GUI + embedded daemon in dev
  package.sh             Build one installable package via `nsh package`
  install.sh             Install/uninstall packaged binary + desktop entry
.github/workflows/ci.yml Lint/test jobs for daemon and desktop-native
```

There is no separate `core/`, `ocr/`, `embeddings/`, `storage/`, `jobs/`,
`mcp/`, or `docs/` tree. Shared domain rules live in `daemon/src/` (used by
both daemon and desktop app). Keep documentation in the READMEs unless a
dedicated `docs/` directory is introduced.

## Data flow

1. Focus inference: `daemon/src/focus.rs` reads Hyprland's `activewindow` over
   its IPC socket and parses app class/title, workspace, monitor, pid,
   fullscreen, and geometry (`at`, `size`). When no window is focused it emits
   no focused observation; when the socket is unavailable it fails closed
   unless `privacy.require_focus` is disabled.
2. Skip validation: built-in categories plus configurable class/title/workspace
   skip and allow rules decide separately whether capture, OCR, embedding, and
   LLM context are allowed. Skips are evaluated before capture and again before
   network operations. Skipped observations are logged without frame content.
3. Capture: `daemon/src/capture.rs` runs the configured screenshot command
   (default `grim -t png -`) once per interval (default 90 s). When
   `capture.capture_focused_window` is enabled and the compositor reported
   usable geometry, `grim` gets `-g "x,y wxh"`; missing/malformed geometry
   skips the run (fail closed) and other screenshot commands fall back to
   their configured behavior. Idle frames debounce the next capture by
   `capture.idle_debounce_secs`.
4. Change detection: convert the PNG to grayscale when configured, compare
   with the previous frame using pixel-wise XOR or absolute difference, apply
   the pixel threshold, and run connected component labeling with padding and
   bounds to produce cropped changed regions. Each region is cropped to a PNG
   with stored hash and byte size.
5. No-op handling: when the changed ratio is below the idle threshold, record
   an idle observation (`idle` + `diff_result` with `is_idle = true`) and skip
   OCR/embedding.
6. Persistence: every record is appended to the LevelDB event log with a
   timestamped key. Capture runs are also written to PostgreSQL when a database
   URI is configured.
7. Async worker: OCR, embeddings, vector-store upserts, and PostgreSQL writes
   run on a separate worker task fed by a bounded channel so the capture loop
   never waits on network or database calls. A full queue drops work explicitly
   and logs `work_dropped`.
8. Jobs: `daemon/src/jobs.rs` schedules project inference, hourly/daily
   summaries, AI capture descriptions, and hourly retention cleanup, recording
   job output events. LLM jobs are disabled until endpoints are configured.
9. Desktop reads: `daemon/src/ipc.rs` serves a read-only `/snapshot` over a
   user-only Unix socket with a bounded recent-event tail; the GUI also reloads
   config and reads local notes/crops directly. The desktop app starts an
   embedded daemon when no external daemon is running.
10. Copilot: `apps/desktop-native/src/backend/chat.rs` runs a bounded tool loop
    with `vector_query`, `read_note`, and `update_note`, plus allow-listed
    HTTPS MCP tools from `daemon/src/mcp.rs`. Tool calls, results, sources, and
    errors are rendered as structured UI.

## Configuration

Config lives in one typed JSON document:
`~/.config/hyprrecal/config.json` (override with `HYPRRECAL_CONFIG`).
`apps/desktop-native` Settings edits this file, validates through
`Config::validate`, redacts secret values, preserves the stored database URI
unless replaced, and asks a running daemon to reload via SIGUSR2
(`hyprrecal-daemon reload-config`). Invalid reloads are rejected while the
previous config stays active.

Key settings (nested `config.json` groups; see `daemon/src/config.rs`):

- `daemon`: Hyprland instance, optional `sock_path` / `db_path`, log level/json.
- `capture`: `interval_secs` (default 90), `timeout_ms`,
  `screenshot_command` (default `grim -t png -`),
  `capture_focused_window`, `enforce_skip_list`, `idle_debounce_secs`.
- `privacy`: `retention_mode` (`off`, `hash_only`, `cropped_diff` default,
  `full_frame`), `require_focus`, `use_builtin_skip_rules`, `skip_fullscreen`,
  title/class patterns, extra skip/allow rules, `retention_days` (default 30),
  `max_cropped_regions` (16), `max_cropped_bytes` (8 MiB).
- `diff`: `algorithm` (`absdiff` or `xor`), `pixel_threshold`,
  `min_component_pixels`, `region_padding`, `idle_changed_ratio`, `grayscale`.
- `ocr`, `embeddings`, `vector_store`: `enabled`, `endpoint`, `api_key_env`,
  model/collection settings, timeouts, bounded retries.
- `database`: PostgreSQL `uri` (or env override, default env var
  `DATABASE_URL`), schema, pool size, connect timeout.
- `llm`: endpoint, `api_key_env`, model, timeout, retries, max tokens,
  temperature.
- `project_tracking`, `summaries`, `capture_descriptions`: enable flags,
  thresholds, schedules, predefined project rules.
- `chat`: enabled, top_k, context limit, allowed local/MCP tools.
- `mcp`: optional HTTPS-only servers with env var names for API keys.
- `gui_settings`: editor/UI preferences and quick capture presets.

Environment overrides:

- `HYPRRECAL_CONFIG`: config path.
- `HYPRRECAL_DATA_DIR`: data directory (default `~/.local/share/hyprrecal`).
- `HYPRRECAL_HYPR_SOCKET`: explicit Hyprland IPC socket override.
- `DATABASE_URL`: overrides database URI.
- API key env names configured per service (`HYPRRECAL_OCR_API_KEY`,
  `HYPRRECAL_EMBEDDING_API_KEY`, `HYPRRECAL_VECTOR_API_KEY`,
  `HYPRRECAL_LLM_API_KEY` by default, plus each MCP server's key env).

Validate config at startup with actionable errors. Never log or export secret
values.

Skip rules are evaluated before capture and again before network operations.

Default skip categories:

- Video players: mpv, vlc, totem, celluloid, steam games, lutris/Wine games.
- Games: games, Steam overlay/game sessions, emulators, and fullscreen windows
  when `skip_fullscreen` is enabled.
- Privacy-sensitive: password managers, 1Password, Bitwarden, KeePass,
  secret managers, terminals with secret-like titles, and browser windows whose
  title indicates incognito/private mode.
- User-defined: class/title regex, workspace, and per-rule flags that may
  independently disable capture, OCR, embedding, and LLM context.

## Storage and retention

Data directory contains:

- `leveldb/`: append-only event log keyed
  `log/<utc-ms>/<seq>/<event_type>` plus `meta/sequence`. Event types include
  `daemon_start`, `daemon_stop`, `daemon_error`, `focus_observation`,
  `focus_unavailable`, `capture_skipped`, `frame`, `diff_result`, `idle`,
  `capture_run`, `work_dropped`, `ocr_result`, `embedding`, `project_inference`,
  `summary`, `capture_description`, `retention_prune`, and `*_error` records.
- `ipc.sock` and `daemon.pid`: local daemon IPC and pid.
- `crops/<run_id>/NNN.png`: cropped changed regions in `cropped_diff` and
  `full_frame` modes.
- `frames/<run_id>.png`: full screenshots only in explicit `full_frame` mode.
- `notes.json`: GUI notes; `capture_descriptions.json`: editable capture
  descriptions.

Retention cleanup runs hourly (and on startup): events older than
`privacy.retention_days` are deleted from LevelDB in bounded batches, along with
expired crop directories and full-frame files. Artifacts carry capture-run
timestamp sidecars (`.captured_at` / `<frame>.captured_at`) and expire by that
recorded time rather than filesystem mtime; legacy artifacts without sidecars
fall back to mtime. `off` and `hash_only` store no
image files; metadata and hashes are still time-backed.

## PostgreSQL and migrations

- Forward-only SQL migrations live in `daemon/migrations/`; apply with
  `hyprrecal-daemon migrate-db` or automatically at daemon startup when the
  database is configured.
- Use parameterized queries only; JSONB for structured evidence, real columns
  for queryable fields, indexes by time/status.
- Database failures must not block capture; LevelDB stays the local source of
  truth and errors are logged as events.
- Never put database credentials in arguments, logs, or source files.

## LLM jobs, chat, and MCP

- Jobs are scheduled, bounded, and recorded as timestamped events with model
  and evidence context. Project inference persists confidence and acceptance
  against `project_tracking.threshold`; it does not silently create or rename
  projects. Hourly/daily summaries aggregate time-backed evidence.
- Chat uses a bounded number of tool rounds. Local tools (`vector_query`,
  `read_note`, `update_note`) are validated; MCP tools must be HTTPS (or
  explicitly disabled https-only mode for local testing only when `mcp.allow_https_only = false`),
  match `chat.allowed_tools`, obey timeouts, avoid cross-host redirects, and
  have bounded tool-result sizes. Never expose secrets or raw skipped-window
  content to the model.
- Render chat tool calls/results, sources, and confidence in structured UI
  components, not raw JSON text.

## Desktop app (Rust-native NSH)

`apps/desktop-native` is the primary app: one binary containing the NSH GUI
and an embedded daemon started automatically when no external daemon is
running (`HYPRRECAL_NO_EMBEDDED_DAEMON=1` disables autostart). Do not add a
webview or reintroduce Tauri for new features.

- UI is built with `nsh-core` / `nsh-base` components and stays lightweight:
  avoid heavy state/JS bundles, large fonts, and unbounded data in memory.
  Follow the NSH and NSH design skill guides in `.agents/skills/nsh*`.
- Keep pages structured: render records, config, chat tools, health, and
  audits with cards, tables, badges, meters, tabs, and typed form fields.
  Never dump raw JSON/event payloads or plain text logs into the UI.
- Pages: Dashboard, Timeline, Projects, Summaries, Chat, Notes, Settings,
  Privacy / Data. Settings edits the real `config.json` with validation and
  secret redaction; Privacy / Data exposes retention controls, skip audit,
  export, and confirmed local log deletion.
- Backend modules in `apps/desktop-native/src/backend/` read IPC snapshots,
  local config/notes/crops, and run chat tools; keep blocking file I/O off the
  UI thread.
- Hyprland-friendly behavior: wayland-compatible, minimum usable window size,
  no X11-only assumptions.
- Legacy `apps/desktop/` (Tauri + React) is kept as reference/user work. Do not
  delete or rewrite it unless explicitly asked. If legacy React UI must be
  touched, use shadcn components only; do not add another UI component library.

## Development conventions

- Rust: format with `cargo fmt --all`; lint with
  `cargo clippy --all-targets --all-features -- -D warnings`; test with
  `cargo test --all-targets`. Run separately in `daemon/` and
  `apps/desktop-native/`; avoid parallel cargo builds of the same target.
- SQL: one forward migration per change; no destructive data changes without an
  explicit migration note.
- Errors: typed errors with context; log at boundaries, not in every helper.
  Never log secrets.
- Tests: deterministic unit tests for diff/CCL, skip rules, config parsing,
  retention pruning, time-window queries, and focused capture args;
  integration tests with temporary dirs/LevelDB. UI tests render every page
  and assert no raw JSON dumps.
- Benchmarks: keep capture/diff latency and memory bounded; justify regressions
  that materially increase resource use.
- Documentation: keep `README.md`, `apps/desktop-native/README.md`, and this
  file accurate when behavior, config keys, schema, or privacy semantics change.
- Packaging: `./scripts/package.sh` produces the single-binary app in
  `dist/`; `./scripts/install.sh --user` installs it. Verify the packaged
  binary (isolated config/data, embedded daemon start, clean SIGTERM exit)
  after packaging changes.

## Definition of done

A change is done only when:

1. Behavior matches this document and does not violate skip/privacy rules.
2. Data written is rich, time backed, and queryable.
3. Resource impact is measured or reasoned and remains minimal; unused code,
   dependencies, and stale comments are removed rather than hidden.
4. The smallest relevant checks pass: format, lint (`-D warnings`), targeted
   tests, and `nsh check .` for desktop-native UI changes.
5. UI changes use fitting NSH components, structured rendering, and
   Hyprland/Wayland constraints.
6. Secrets are never committed or logged.
