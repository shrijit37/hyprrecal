# HyprRecal desktop (Rust native, NSH)

Native Shell (Rust) desktop app for HyprRecal. It is the primary app: one
single-binary package with the GUI and an embedded daemon. No webview.

## Run

```bash
cd apps/desktop-native
cargo run
# or, if nsh is configured for this target:
nsh run .
```

The app starts its embedded daemon when no external daemon is running. Set
`HYPRRECAL_NO_EMBEDDED_DAEMON=1` to point at an external daemon instead. It
reads the same local daemon data sources as the daemon:

- config: `~/.config/hyprrecal/config.json` (or `HYPRRECAL_CONFIG`)
- IPC socket: daemon unix socket (live snapshot)
- fallback: local files and LevelDB log tail when the daemon is stopped

## Start daemon + GUI together

From repo root:

```bash
./scripts/start.sh
```

The script creates a dev config/data dir (`.dev/` by default) and starts the
GUI with its embedded daemon (one process). Use `HYPRRECAL_DEV_DIR` to move the
dev state.

## UI

All pages render real data/config through structured components (cards,
tables, badges, meters, toggles and typed inputs) instead of raw text/JSON
dumps:

- Dashboard: live snapshot, health badges, today's timeline, idle ratio, skip counts
- Timeline: capture runs, crop gallery/lightbox, editable descriptions, event table
- Projects: inferred projects with confidence/thresholds, tracking rules
- Summaries: hourly/daily summary cards with model and token metadata
- Chat: conversation with structured tool-call/tool-result cards, local notes, vector query, and MCP tools
- Notes: local notes list/editor (`notes.json`)
- Settings: typed form bound to `config.json`, validated on save, secrets redacted; includes focused-window capture, idle debounce, retention days, endpoints, MCP servers
- Privacy / Data: retention and privacy settings, skip audit grouped by reason, rule cards, export/delete

`cargo run -- --print-default-config` prints a default config document for
scripts (the packaged binary is a GUI host; use the script or `cargo run` for
development config generation).

## Retention / local data

Cropped diff images are stored in `crops/<run_id>/` by default
(`privacy.retention_mode = "cropped_diff"`). `hash_only` and `off` store no
images; `full_frame` explicitly enables full screenshots in `frames/`. Hourly
retention cleanup removes events and artifacts older than
`privacy.retention_days`.

## Package

From repo root: `./scripts/package.sh` writes `dist/HyprRecal/` and
`dist/HyprRecal.tar.gz`. `./scripts/install.sh --user` installs the packaged
binary as `hyprrecal-desktop` with desktop entry and icons.

## Tests

```bash
cargo test --all-targets
cargo clippy --all-targets --all-features -- -D warnings
nsh check .
```
