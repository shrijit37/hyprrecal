# hyprrecal

Hyprland-first, local-first screen memory and work copilot.

`hyprrecal` is a lightweight background daemon that observes the focused window,
captures screenshots on a configurable interval, detects visual changes, stores
rich time-backed records, and prepares context for an LLM-powered copilot. The
long-term goal is a Tauri desktop app with a chat UI, project tracking, search,
summaries, and notes — optimized for Hyprland and Wayland, not X11.

> **Status:** early scaffold. The Rust daemon builds and has unit/integration
> tests. The Tauri GUI is scaffolded with a left navigation shell and a
> "Today at a glance" home page that reads live daemon data through a typed IPC
> command and a read-only Unix socket. PostgreSQL schema/migrations,
> vector-store adapter, retention enforcement, and MCP client are not
> implemented yet. See [Scope and TODOs](#scope-and-todos).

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
apps/desktop/  Tauri v2 shell + React/TypeScript UI (Kino components only)
daemon/        Rust background service: capture, focus inference, diff, jobs, log
scripts/       Development and (future) installation helpers
```

The desktop crate depends on `daemon/` as a path dependency and reuses its
config schema, socket-path helper, and read-only log query instead of
duplicating domain rules. The daemon serves a bounded, in-memory event tail
over a user-only Unix socket (`daemon.sock_path`, default
`$HYPRRECAL_DATA_DIR/ipc.sock`); the GUI reads that socket while the daemon is
running and falls back to a direct log read when it is stopped. OCR/embedding
adapters, storage, jobs, MCP, and docs will be split into their own crates as
the relevant code lands. See `AGENTS.md` for the authoritative architecture
and conventions.

## Build and test

```bash
cd daemon
cargo build --release
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

The binary is `daemon/target/release/hyprrecal-daemon`.

Desktop app (from `apps/desktop/`):

```bash
bun install
bun run build                 # tsc + vite build
bun run tauri dev             # Tauri shell + frontend
cd src-tauri && cargo fmt --all -- --check
cd src-tauri && cargo clippy --all-targets --all-features -- -D warnings
cd src-tauri && cargo test --lib
```

The UI is Kino-only (`components/kino/`) with UI SDK primitives; no second
component library. Window behavior is Wayland/Hyprland friendly: no X11
assumptions, and a `Mod+B` sidebar shortcut (call out the matching Hyprland
keybind in your config). The shell does not impose a fixed minimum window size:
on a fractional-scaled monitor, a tiled window narrower than the minimum would
make WebKit's viewport wider than the window surface, which renders fine but
shifts every click target. Leaving the minimum unset keeps the CSS viewport
equal to the actual window at any tiled, floating or resized shape.

### Appearance

Settings → Appearance offers **System / Light / Dark** using Kino's
`ThemeSegmentedControl`, and the sidebar footer has a one-click light/dark
toggle. Both stay in sync through Kino preferences stored in the browser under
`theme` (not in `config.json`); `System` follows `prefers-color-scheme`. The
choice is written to `<html>` as the shadcn `dark`/`light` class plus
`color-scheme` before first paint, so all shadcn color tokens (`--background`,
`--primary`, `--sidebar-*`, and the rest) switch together.

Settings → **Color variant** switches the accent hue between **Hyprland,
Blue, Green and Rose** using a Kino `SegmentedControl`. The choice is saved in
the browser under `accent` and written to `<html>` as `data-accent` before first
paint; the stylesheet then recolors `--primary`, `--primary-foreground`,
`--ring`, `--accent`, the sidebar tokens and the chart ramp for both light and
dark modes. These match the daemon's `gui_settings.accent` options. The card
also shows the resulting shadcn tokens as live swatches, so the palette updates
as you switch.

### Dashboard calendar

The home page has a to-do calendar: a compact week strip by default, expanding
to a month grid with an agenda for the selected day. Dates, completion toggles
and keyboard/wheel/drag week navigation all work; movements use Kino's motion
roles (press, enter, exit, morph), and the highlight recolors with the accent
variant.

The component has no data-source code of its own. It takes a
`TodoCalendarAdapter` (`listItems`, `setCompleted`, optional `selectDate`) from
`src/types/todo-calendar.ts`; the dashboard currently passes an empty in-memory
adapter from `src/lib/todo-calendar-adapter.ts`, so the agenda starts empty.
Replacing
that with a daemon/IPC-backed adapter is the only change needed to connect
real to-dos — see the `TODO(backend)` notes in the adapter and `HomePage`.

## Run

To run the daemon **and** the GUI together with live data on the dashboard:

```bash
./scripts/start.sh                       # build if needed, then launch both
./scripts/start.sh --interval 10         # capture every 10s
./scripts/start.sh --rebuild --release
```

`start.sh` puts both processes on the same `HYPRRECAL_CONFIG` and
`HYPRRECAL_DATA_DIR`, waits for the daemon's read-only socket, then starts
`bun run tauri dev`. Ctrl-C stops the GUI tree and the daemon. Override the
isolated runtime directory with `HYPRRECAL_DEV_DIR`.

For the daemon alone (isolated `.dev/` config/data, debug logging, and warnings
when Hyprland prerequisites are missing):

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

- The other UI pages (timeline, projects, summaries, chat, notes, settings,
  privacy/data) are navigation placeholders; only the dashboard is wired up.
- PostgreSQL migrations, parameterized persistence, and vector-store adapter.
- Retention cleanup job that actually deletes aged logs/crops (config field
  exists; enforcement does not).
- Custom HTTPS MCP client and the allow-listed chat tool runtime.
- Mainstream installer (`scripts/install.sh` is an intentional placeholder).
- Real LLM prompt/context assembly for project inference and summaries; current
  jobs are coarse stubs that log responses.
- The daemon's IPC endpoint is read-only and unauthenticated beyond Unix socket
  permissions (`0600`). It serves a bounded recent-event tail, not arbitrary
  SQL or historical queries.

## License

TBD.
