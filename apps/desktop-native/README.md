# HyprRecal desktop app (Rust native, NSH)

This is the single Rust crate for HyprRecal. It builds two entry points:

- `hyprrecal-desktop-native`: the only GUI. One binary contains the NSH GUI and
  an embedded daemon. It has no webview. The `gui` feature is on by default.
- `hyprrecal-daemon`: the headless CLI. Build it with
  `--no-default-features --bin hyprrecal-daemon`. It has no NSH or GUI
  dependencies.

The daemon core is the `src/daemon/` module tree. Port implementations
(LevelDB, filesystem, HTTP, MCP, Hyprland focus and events) are in
`src/adapters/`. The GUI backend is in `src/backend/`, and NSH pages are in
`src/ui/`. The `daemon` module never imports `backend` or `ui`.

## Run

```bash
cd apps/desktop-native
cargo run
# or
nsh run .
```

The app starts its embedded daemon when no external daemon runs. Set
`HYPRRECAL_NO_EMBEDDED_DAEMON=1` to use an external daemon.

Run the headless daemon or CLI:

```bash
cargo run --no-default-features --bin hyprrecal-daemon -- run
cargo run --no-default-features --bin hyprrecal-daemon -- summarize --minutes 30
cargo run --no-default-features --bin hyprrecal-daemon -- mcp-server
```

The app reads these local sources:

- config: `~/.config/hyprrecal/config.json` (or `HYPRRECAL_CONFIG`)
- IPC socket: the daemon Unix socket for a live snapshot
- fallback: local files, the LevelDB log tail, and the activity window when the
  daemon is stopped

## Start the daemon and GUI together

From the repository root:

```bash
./scripts/start.sh
```

The script makes a development config and data directory (`.dev/` by default).
It starts the GUI with its embedded daemon in one process. Set
`HYPRRECAL_DEV_DIR` to use a different directory.

## UI

All pages show real data and config through structured components: cards,
tables, badges, meters, toggles, and typed inputs. The app does not show raw text
or JSON dumps.

- Dashboard: live snapshot, health badges, today's timeline, idle ratio, and
  skip counts.
- Timeline: selectable 24-hour activity bar with colored status blocks,
  keyboard selection, and hover or focus tooltips. The screenshot stage shows
  the selected run's full screenshot and draws changed regions as overlay
  blocks. Hover or focus a region block to blur the background and show that
  region's extracted OCR text and capture details. If the full screenshot was
  not retained, the stage maps retained regions on the original frame geometry
  and shows a retention notice. It does not show a crop as a separate fallback
  image. An Enlarge full screenshot control opens a retained full frame. One
  expandable activity section shows block status, run details, editable
  descriptions, and bounded events.
- Projects: inferred projects with confidence and thresholds, and tracking
  rules.
- Summaries: hourly, daily, weekly, and custom summary cards with model, token,
  curation, and activity metadata. The page also shows advisory memory insights.
- Chat: conversation with structured tool-call and tool-result cards. Local
  tools cover notes, capture search, summaries, projects, memory insights, and
  vector query. Optional web search and MCP tools appear when configured.
- Notes: local notes list and editor (`notes.json`).
- Settings: typed form bound to `config.json`. The page validates values and
  hides secrets. It includes capture mode, smart intervals, crop TTL, retention
  days, summaries, memory patterns, endpoints, web search, and MCP servers.
  OCR and embeddings pick a local or HTTP provider and a local model id. When
  the provider is local, the OCR section shows its OCR model card and the
  embeddings section shows one card per embedding model. A Local runtime
  section shows the shared ONNX Runtime card. Each card shows measured
  storage, RAM, CPU, GPU, and quality notes plus Download, Cancel, and Delete
  buttons.
- Privacy / Data: retention and privacy settings, skip audit grouped by reason,
  rule cards, export, and delete.

Below 760 px window width, the sidebar hides and navigation moves to a compact
header strip. Secondary status copy hides. Pages reflow, and tables and
navigation scroll horizontally. The Timeline stage refits after each resize. In
short windows the Timeline keeps its time bar pinned and scrolls the stage.

`cargo run -- --print-default-config` prints a default config document for
scripts. The packaged binary is a GUI host. Use the script or `cargo run` to
make a development config.

## Retention and local data

The app stores cropped diff images in `crops/<run_id>/` by default
(`privacy.retention_mode = "cropped_diff"`). `hash_only` and `off` store no
images. `curated` keeps originals in `frames/` until a summary deletes them.
`full_frame` enables full screenshots in `frames/` with normal retention.
Hourly retention cleanup removes events and artifacts older than
`privacy.retention_days`. Crops use `privacy.crop_ttl_hours` (default 3).

## Package

From the repository root, `./scripts/package.sh` writes `dist/HyprRecal/` and
`dist/HyprRecal.tar.gz`. `./scripts/install.sh --user` installs the packaged
binary as `hyprrecal-desktop` with a desktop entry and icons.

## Reload

Settings saves the real `config.json` and asks a running daemon to reload. The
embedded app delivers the reload in-process. An external daemon receives
SIGUSR2 (`hyprrecal-daemon reload-config`).

## Tests

```bash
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
