# HyprRecal

Hyprland-first, local-first screen memory / work copilot (early, Rust-native).

HyprRecal watches the focused Hyprland window, captures screenshots on an interval, detects meaningful visual changes, stores time-backed records locally, and exposes that context to a native desktop GUI.

## What's in this repo

- `daemon/` — Rust daemon library + `hyprrecal-daemon` CLI (capture, focus inference, diff/OCR/embedding/vector pipeline, jobs, PostgreSQL sink, HTTPS MCP client, local LevelDB event log, local IPC snapshot socket)
- `apps/desktop-native/` — **Rust-native Native Shell (NSH) desktop GUI** (no webview); primary app, one binary with an embedded daemon
- `apps/desktop/` — legacy Tauri + React GUI (kept as reference during the shift; not the primary app)
- `scripts/` — dev/start/install/package helpers
- `AGENTS.md` — architecture, privacy rules, and development conventions

## Status (early but runnable)

Implemented / working now:

- Hyprland-first focus observation (class, title, workspace, monitor, pid, fullscreen, geometry) + default skip/privacy rules (video, games, private/incognito, password managers, user regex/workspace rules)
- Interval capture + pixel-diff change detection (grayscale, XOR/absolute difference, connected-component regions, idle threshold)
- Focused-window capture: when `capture.capture_focused_window` is on, `grim` uses the reported focused window geometry (`-g`) and the run is skipped if geometry is missing; other screenshot commands fall back to their configured behavior
- Idle debounce (`capture.idle_debounce_secs`) delays the next capture after an idle frame
- Local append-only LevelDB event log (time-backed) + local Unix-socket snapshot endpoint for GUI reads
- Retention cleanup: hourly (and startup) deletion of events, crop directories, and full-frame files older than `privacy.retention_days`, using recorded capture-run timestamps (not file mtimes)
- Retention modes: `off`, `hash_only`, `cropped_diff` (default; crop PNGs only), `full_frame` (explicit opt-in full screenshots stored under `frames/`)
- Rust-native NSH desktop app with structured native UI components (cards, tables, badges, meters, forms — no raw JSON dumps) and one embedded daemon process:
  - Dashboard (live snapshot/health, today's timeline, idle ratio, skipped windows)
  - Timeline (capture-run cards, crop gallery/lightbox, editable descriptions, event table)
  - Projects (inferred projects with confidence/threshold meters, tracking rules)
  - Summaries (hourly/daily summary cards with ranges, model and token metadata)
  - Chat (structured tool-call/tool-result cards, local notes, vector query, and MCP tools)
  - Notes (local `notes.json`, create/edit/delete)
  - Settings (typed controls bound to the real `config.json`; validates, preserves redacted secrets, signals daemon reload; includes focused capture, idle debounce, retention days)
  - Privacy / Data (skip audit grouped by reason, rule cards, retention controls, export, confirmed delete)
  - Embedded in-process daemon autostart + refresh/polling
- Tests: daemon unit/integration (`cargo test --manifest-path daemon/Cargo.toml`) and native headless UI/integration (`cd apps/desktop-native && cargo test`)

Implemented but needing your endpoints/credentials to be live:

- PostgreSQL persistence: forward-only embedded migrations (`daemon/migrations/`, `hyprrecal-daemon migrate-db`), idempotent schema + `runs` table/indexes, psql writes
- Vector-store search: chat `vector_query` tool (embeds the query, queries the store)
- LLM project tracking, summaries, and capture descriptions (daemon jobs)
- Chat tool execution: notes (`read_note`/`update_note`), vector search, and HTTPS MCP tools
- MCP HTTPS client: JSON-RPC over Streamable HTTP, https-only by default, timeouts, no redirects, per-server API-key env, bounded tool results

Not included yet:

- Live integration verification against real PostgreSQL / vector store / LLM / MCP endpoints (needs credentials; local test doubles cover parsing/client behavior)
- Rich screenshot annotation UI beyond the crop viewer
- Code signing / store distribution (local packaging works: `scripts/package.sh`)

## Requirements

- Linux + Hyprland (Wayland)
- Rust toolchain (`cargo`)
- `grim` for screenshots (Wayland screenshot command)
- Python 3 (for helper scripts)
- NSH CLI (`nsh`) for `nsh run/check` and packaging workflows (optional for `cargo run`)

## Quick start (dev)

Build and run the native GUI with its embedded daemon (one process):

```bash
./scripts/start.sh
```

Options:

```bash
./scripts/start.sh --interval 10
./scripts/start.sh --rebuild
./scripts/start.sh --release
```

The script uses a dev config/data dir (`.dev/` by default) and runs the native GUI with the daemon embedded in the same process. Set `HYPRRECAL_DEV_DIR` to move the dev state, or `HYPRRECAL_NO_EMBEDDED_DAEMON=1` to use an external daemon.

## Run pieces manually

Daemon:

```bash
cargo run --manifest-path daemon/Cargo.toml -- run
```

Native GUI:

```bash
cd apps/desktop-native
cargo run
# or
nsh run .
```

## Config

Default config path: `~/.config/hyprrecal/config.json` (or `HYPRRECAL_CONFIG`).

The GUI Settings page edits the real config file. Secrets (like the database URI) are redacted in UI reads and preserved when saving unless replaced. The daemon reloads config on SIGUSR2 (`hyprrecal-daemon reload-config`) and rejects invalid configs while keeping the previous one active. Key groups: `daemon`, `capture`, `privacy`, `diff`, `ocr`, `embeddings`, `vector_store`, `database`, `llm`, `project_tracking`, `summaries`, `capture_descriptions`, `chat`, `mcp`, `gui_settings`; see `daemon/src/config.rs` and `AGENTS.md` for details.

API keys come from environment variables named by each service's `api_key_env` (defaults: `HYPRRECAL_OCR_API_KEY`, `HYPRRECAL_EMBEDDING_API_KEY`, `HYPRRECAL_VECTOR_API_KEY`, `HYPRRECAL_LLM_API_KEY`); the database URI resolves `DATABASE_URL` first.

## Local data

Default data dir: `~/.local/share/hyprrecal/` (or `HYPRRECAL_DATA_DIR`)

- `leveldb/` — event log (time-backed)
- `ipc.sock` — daemon snapshot socket (user-only, read-only)
- `daemon.pid` — daemon pid
- `notes.json` — GUI notes
- `crops/<run_id>/` — cropped diff PNGs (`cropped_diff` default / `full_frame`)
- `frames/<run_id>.png` — full frames only when `retention_mode = full_frame`
- `capture_descriptions.json` — editable capture descriptions

Retention cleanup removes expired events and artifacts according to `privacy.retention_days` (default 30).

## Install (local/user)

```bash
./scripts/install.sh --user
```

This packages the app if needed (`scripts/package.sh`) and installs the single binary as `~/.local/bin/hyprrecal-desktop`, plus a desktop entry, AppStream metainfo and icons. The app starts its embedded daemon automatically when no external daemon is running.

Options: `--system` (`/usr/local`, sudo), `--prefix <dir>`, `--uninstall` (removes the binary/desktop entries but keeps config and data), `--dry-run`.

## Package (local release artifacts)

```bash
./scripts/package.sh
```

Artifacts are written to `dist/`:

- `dist/HyprRecal/` — self-contained Linux app directory (single binary + desktop entry, metainfo and icons)
- `dist/HyprRecal.tar.gz` — distributable tarball of the same app directory

## Privacy / safety model

- Skip rules are enforced before capture and before network work (privacy-sensitive windows/categories are skipped by default).
- Local-first storage by default; full screenshots are only stored when the user explicitly selects `retention_mode = full_frame`.
- Network/LLM/vector features are config-gated and stay explicit/bounded (timeouts, retries, payload caps); capture never blocks on network work.
- No secrets are written to source, config snapshots, or exports; the GUI redacts them.

## Development checks

```bash
cargo fmt --manifest-path daemon/Cargo.toml --all -- --check
cargo clippy --manifest-path daemon/Cargo.toml --all-targets --all-features -- -D warnings
cargo test --manifest-path daemon/Cargo.toml --all-targets

cd apps/desktop-native
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
nsh check .
```

## License

No license file is currently included (add one before public distribution).
