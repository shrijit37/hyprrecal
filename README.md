# hyprrecal

Hyprland-first, local-first screen memory and work copilot.

`hyprrecal` is a lightweight background daemon that observes the focused window,
captures screenshots on a configurable interval, detects visual changes, stores
rich time-backed records, and prepares context for an LLM-powered copilot. The
long-term goal is a Tauri desktop app with a chat UI, project tracking, search,
summaries, and notes — optimized for Hyprland and Wayland, not X11.

> **Status:** early scaffold. The Rust daemon builds and has unit/integration
> tests. The Tauri GUI, PostgreSQL schema/migrations, vector-store adapter,
> retention enforcement, and MCP client are not implemented yet. See
> [Scope and TODOs](#scope-and-todos).

## Design principles

- **Hyprland first.** Focus is inferred from the Hyprland IPC socket; screenshots
  use `grim` on Wayland by default.
- **Local first.** The append-only event log is LevelDB. Network adapters are
  opt-in, bounded by timeouts/retries, and run off the capture loop.
- **Privacy by default.** Skipped windows are never captured, OCR'd, embedded,
  or summarized. Only cropped diffs are retained by default; full screenshots
  are never persisted permanently.
- **Time-backed data.** Every observation, diff, OCR result, embedding, and job
  carries UTC millisecond timestamps and provenance.

## Layout

```
daemon/     Rust background service: capture, focus inference, diff, jobs, log
scripts/    Development and (future) installation helpers
```

Shared domain types, the Tauri app, OCR/embedding adapters, storage, jobs, MCP,
and docs will be split into their own crates as the relevant code lands. See
`AGENTS.md` for the authoritative architecture and conventions.

## Build and test

```bash
cd daemon
cargo build --release
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

The binary is `daemon/target/release/hyprrecal-daemon`.

## Run

For development (uses an isolated `.dev/` config/data directory, forces debug
logging, and warns when Hyprland prerequisites are missing):

```bash
./scripts/dev.sh                # rebuild when sources changed
./scripts/dev.sh --rebuild
./scripts/dev.sh --interval 10  # capture every 10s
```

Useful commands:

```bash
hyprrecal-daemon init-config          # print a default config document
hyprrecal-daemon check                # validate config, print resolved settings
hyprrecal-daemon gui-schema           # print UI metadata as JSON
hyprrecal-daemon query --event-type diff_result --limit 20
hyprrecal-daemon reload-config        # ask a running daemon to reload config
```

Prerequisites for live capture: Hyprland (`HYPRLAND_INSTANCE_SIGNATURE` and its
IPC socket) and `grim`. Without a focus signal the daemon starts but **fails
closed**: it records `focus_unavailable` and `capture_skipped` and takes no
screenshot. The daemon does not evaluate skip rules against empty window
data. Set
`privacy.require_focus` to `false` only if you explicitly want to capture on
other compositors.

## Configuration

Config is a JSON document at `$XDG_CONFIG_HOME/hyprrecal/config.json`
(override with `HYPRRECAL_CONFIG`). Data defaults to the XDG data directory
(override with `HYPRRECAL_DATA_DIR`). Secrets are read from environment
variables named by the `*_api_key_env` fields, never from the config file.

PostgreSQL uses `database.uri` in `config.json`. The environment variable named
by `database.uri_env` (`DATABASE_URL` by default) takes precedence. The daemon
maps the URI to libpq `PG*` variables for the `psql` child process so
credentials do not appear in its command line.

Key defaults: capture interval 90s, `absdiff` pixel diff, cropped-diff
retention, 30-day retention window, 16 max crop regions, 8 MiB max crop bytes.
Built-in skip rules cover video players, games/launchers, emulators, password
and secret managers, and fullscreen windows. User skip/allow rules can act on
class, title, and workspace independently of each other and of capture/OCR/
embedding/LLM phases. `privacy.require_focus` (default `true`) makes an
unavailable focus signal skip capture rather than silently bypass those rules.

Run `hyprrecal-daemon check` after editing config; it reports actionable
validation errors and redacts secrets.

## Scope and TODOs

Deliberately not implemented yet (tracked here so the gap is explicit):

- Tauri desktop shell and shadcn UI pages (dashboard, timeline, projects,
  summaries, chat, notes, settings, privacy/data).
- PostgreSQL migrations, parameterized persistence, and vector-store adapter.
- Retention cleanup job that actually deletes aged logs/crops (config field
  exists; enforcement does not).
- Custom HTTPS MCP client and the allow-listed chat tool runtime.
- Mainstream installer (`scripts/install.sh` is an intentional placeholder).
- Real LLM prompt/context assembly for project inference and summaries; current
  jobs are coarse stubs that log responses.

## License

TBD.
