# AGENTS.md

## Project

Hyprland-first, local-first screen memory and work copilot.

This project is a lightweight alternative to Pieces OS optimized for Hyprland. A background daemon observes the focused window, captures screenshots at a configurable interval, detects visual changes, extracts text, stores time-backed records, and exposes an LLM-powered copilot through a Tauri desktop app.

Core product intent:

- Infer what the user is working on from the focused window.
- Record rich, timestamped context instead of opaque screen snapshots.
- Turn that context into project tracking, summaries, search, and notes.
- Stay extremely light on CPU, memory, storage, and GPU.
- Treat Hyprland as a first-class platform, not an afterthought.

`AGENTS.md` is authoritative for coding agents. Read it before making changes.

## Non-negotiables

- Keep daemon and GUI ultra lightweight. Prefer event-driven code over polling; avoid busy loops and unnecessary allocations/copies.
- Hyprland first. Use native Hyprland interfaces where possible and degrade gracefully elsewhere.
- Local-first where practical. Network calls must be explicit, bounded, retryable, and never block the capture loop.
- All recorded data must be rich and time backed. Every observation, derivation, and job output has explicit timestamps and provenance.
- Never store full screenshots permanently unless the user explicitly enables it. Store cropped diffs plus metadata by default.
- Respect skip lists and privacy rules. Never infer, upload, OCR, embed, or summarize skipped windows.
- Secrets (API keys, database URIs, tokens) come from environment variables or OS keyring, never source files or logs.
- Prefer boring, explicit code: small modules, clear invariants, typed boundaries, no hidden global state.
- Do not silently narrow scope. If something is not implemented, leave a concrete TODO in code and mention it in the final response.

## Architecture

Expected top-level layout; create missing directories only when the relevant code is added.

```text
apps/
  desktop/          Tauri app: Rust shell + React/TypeScript UI (shadcn only)
daemon/             Rust background service: capture, focus inference, diff, scheduling
core/               Shared domain types, config schema, hashing, time utilities
ocr/                OCR client abstraction and endpoint implementation
embeddings/         Cloud embedding API client
storage/            PostgreSQL persistence, migrations, vector-store adapter
jobs/               LLM jobs: project tracking, hourly/daily summaries
mcp/                Custom HTTPS MCP client support
docs/               Architecture, setup, privacy, configuration reference
```

Prefer a single Rust workspace for daemon and Tauri shell. Keep shared logic in `core/` so GUI and daemon do not duplicate domain rules.

## Data flow

1. Focus inference: daemon reads Hyprland focused-window state through the IPC socket, including app class/title, workspace, monitor, and timestamps.
2. Skip validation: configurable allow/skip rules decide whether the window may be captured, OCR'd, embedded, and summarized.
3. Capture: take one screenshot per configurable interval (default 90 seconds).
4. Change detection: compare with previous frame using pixel-wise XOR/absolute difference, then connected component labeling to compute the cropped changed region.
5. No-op handling: when there is no meaningful diff, record an idle observation with timestamps and do not OCR/embed.
6. OCR: send only the cropped diff to the configured OCR inference endpoint.
7. Embeddings: send OCR text and structured context to the configured cloud embedding API.
8. Vector store: write embeddings and metadata to a highly accurate cloud vector store.
9. Persistence: record the entire run in PostgreSQL using a configurable database URI.
10. LLM jobs: use stored, time-backed context for project inference and summaries.
11. Copilot: expose query, `read_note`, and `update_note` tools to the chat UI, with optional custom HTTPS MCP servers.

## Configuration

Store configuration in a typed schema; support environment overrides for secrets.

Required/expected settings:

- `DATABASE_URL`: PostgreSQL connection URI (required for persistent mode).
- `CAPTURE_INTERVAL_SECS`: default `90`.
- `SCREENSHOT_PATH`, `DIFF_STORAGE_PATH`: storage locations; prefer user data dirs.
- `SKIP_RULES`, `ALLOW_RULES`: ordered rules based on app class, title regex, workspace, and capture/OCR/embed flags.
- Skip by default for video players, games, fullscreen apps, password managers, terminal secret-like titles, and browser windows whose title indicates private/incognito mode.
- `PROJECT_THRESHOLD`: user-tunable confidence threshold for accepting an inferred project.
- `OCR_ENDPOINT`, `OCR_API_KEY_ENV`, `OCR_TIMEOUT_MS`.
- `EMBEDDING_ENDPOINT`, `EMBEDDING_MODEL`, `EMBEDDING_API_KEY_ENV`, `EMBEDDING_DIMENSIONS`.
- `VECTOR_STORE_ENDPOINT`, `VECTOR_STORE_API_KEY_ENV`, `VECTOR_STORE_COLLECTION`.
- `LLM_ENDPOINT`, `LLM_MODEL`, `LLM_API_KEY_ENV`.
- `MCP_SERVERS`: optional list of HTTPS MCP servers with URL and auth configuration.
- `IDLE_THRESHOLD`: pixel change threshold below which a frame is idle.
- `MAX_DIFF_REGIONS`, `MAX_OCR_BYTES`: bounds to prevent runaway cost/memory.

Validate config at startup with actionable errors. Never log secret values.

## Domain model

All timestamps use UTC with millisecond precision. Store local timezone offset separately for human-readable summaries.

Minimum entities:

- `capture_run`: id, started_at, completed_at, duration_ms, trigger, status, error.
- `focus_observation`: id, timestamp, app_class, app_title, workspace_id, monitor_id, pid, is_fullscreen, is_skipped, skip_reason.
- `frame`: id, capture_run_id, timestamp, width, height, previous_frame_id, hash, storage_ref, retained.
- `diff_result`: id, capture_run_id, timestamp, algorithm, threshold, changed_pixel_count, changed_ratio, regions (JSONB), cropped_ref, is_idle.
- `ocr_result`: id, capture_run_id, timestamp, text, language, confidence, latency_ms, endpoint_version.
- `embedding`: id, capture_run_id, timestamp, model, dimensions, vector_store_id, latency_ms.
- `project`: id, name, slug, confidence_threshold, created_at, updated_at, rules (JSONB).
- `project_inference`: id, timestamp, project_id, confidence, reason, evidence_refs.
- `summary`: id, period (hourly/daily), project_id, starts_at, ends_at, content, model, prompt_version, token_usage.
- `note`: id, title, content, project_id, created_at, updated_at, version, source.
- `mcp_server`: id, name, url, enabled, auth_ref, last_seen_at.
- `job_run`: id, kind, status, started_at, completed_at, error, retry_count.

Use append-only records for observations; corrections create new rows/versions rather than mutating history. Include `schema_version` where forward migration matters.

## Skip list behavior

Skip rules are evaluated before capture and again before network operations.

Default skip categories:

- Video players: mpv, vlc, totem, celluloid, steam games, lutris/Wine games.
- Games: any fullscreen game-like app, Steam overlay/game sessions, emulators.
- Privacy-sensitive: password managers, 1Password, Bitwarden, KeePass, incognito/private browsing windows, secret managers.
- User-defined: app class/title regex, workspace, monitor, time window.

A skip rule may independently disable capture, OCR, embedding, and LLM context. Record skipped focus observations with reason, but never record frame content for skipped windows.

## Image diff pipeline

- Convert frames to a stable grayscale/normalized representation for diffing.
- Compute pixel-wise XOR or absolute difference (configurable) against the previous retained frame.
- Apply threshold and ignore small speckles to avoid cursor/noise churn.
- Run connected component labeling on the binary diff mask.
- Merge/expand components into bounded rectangles with padding; cap number and size of regions.
- Crop only changed regions and encrypt/encode them before upload/storage according to privacy config.
- If no meaningful diff: record `is_idle = true` with timestamps and skip OCR/embedding.

Correctness requirements:

- Deterministic region ordering.
- Stable hashes for frames and crops.
- Bounded memory: streaming/limited decoding; never load unbounded screenshots into memory.
- Do not keep full screenshots longer than needed for the next comparison.

## OCR and embeddings

- OCR endpoint accepts cropped diff images only and returns text, confidence, language, and timing.
- Embedding API receives OCR text plus structured context (timestamp, app, project hint, workspace).
- Cloud vector store upserts embeddings with metadata filters for time range, project, app, workspace, and source type.
- All network clients have timeouts, bounded retries with backoff, bounded payloads, and structured error logging.
- Never block capture on OCR/embedding/network calls; queue work with backpressure and drop or fail explicitly when full.

## PostgreSQL and migrations

- Use a configurable PostgreSQL URI from `DATABASE_URL`/config; support SSL settings.
- Keep schema changes in forward-only SQL migrations.
- Use parameterized queries only.
- Index by time, project, app class, and capture_run_id.
- Use JSONB for regions/rules/evidence, but keep queryable fields as real columns.
- Retention policies must be configurable and default to privacy-preserving limits.

## LLM jobs

Jobs are scheduled, idempotent, and recorded in `job_run`.

- Project tracking: infer active project using user-set and predefined rules, embeddings, app/title/workspace signals, and `PROJECT_THRESHOLD`. Persist confidence and evidence; do not rename/create projects below threshold without explicit user action.
- Hourly summary: aggregate observations, OCR text, diffs, and project inferences for the hour.
- Daily summary: aggregate hourly summaries and notable events for the day.
- Summaries include time ranges, project attribution, evidence references, model/prompt version, and token usage.

LLMs must not have unrestricted authority. Tool calls are allow-listed and validated.

## Chat copilot

The dedicated chat page should behave like a smart coworker with continuous screen context.

Required capabilities:

- Query the vector store with filters for time, project, app, and workspace.
- `read_note` and `update_note` tools with validation and version checks.
- Optional custom HTTPS MCP servers; enforce HTTPS, timeouts, allow-lists, and explicit enablement.
- Include relevant time-backed context in prompts; cite evidence/timestamps in answers.
- Show tool calls, sources, and confidence in the UI.
- Never expose secrets or raw skipped-window content to the model.

## Tauri desktop app

- Tauri shell in Rust; React + TypeScript UI using **shadcn components only** for UI.
- Do not add another UI component library (MUI, Chakra, Radix directly, Ant, Bootstrap, etc.).
- Hyprland-friendly behavior: fractional scaling aware, no opaque giant borders, sensible minimum size, global shortcuts via Tauri with Hyprland-friendly keybind docs, wayland-compatible window behavior, no X11-only assumptions.
- Keep the web bundle small; avoid heavy state management, heavy chart libraries, and large fonts.
- IPC commands are typed, minimal, and validated on the Rust side.

### UI pages

## UI components
# icons from:
  bunx --bun shadcn add @lucide-animated
This project's UI uses Kino (https://kinoui.com). Its components are in
`components/kino/`, and the parts they share are in `lib/`.

- Before building a control, look for it in Kino: `npx shadcn@latest search @kino -q "<what you need>"`.
  Add one with `npx shadcn@latest add @kino/<name>`.
- Read a component's docs before using it: https://kinoui.com/docs/components/<name>.md
  (a chart's are at https://kinoui.com/docs/charts/<name>.md).
  The examples there show how its parts fit together. Each one also installs on its own, as a file
  of this project's, named after the page and the example's number: `npx shadcn@latest add @kino/<name>-<number>`.
- Use Kino's [`Button`](https://kinoui.com/docs/components/button) from `components/kino/button` for every button. Import `Button`. Do not write a raw `<button>` or another button component. When a primitive already renders a button, set its `onClick` directly instead of passing a raw `<button>` to `render`. Mark icons with `data-icon="inline-start"` or `data-icon="inline-end"`. Use an `icon` size only with an `aria-label`.
- To change how a component looks or behaves, edit its file in `components/kino/`. Don't wrap it.
- Never write a duration, easing or spring of your own. Time any movement with one of Kino's
  roles (press, enter, exit, layout, morph, draw):
  `duration-(--motion-enter-duration) ease-(--motion-enter-easing)`, with a `motion-reduce:` class
  for anything that travels.
- Size controls and surfaces with the density tokens, such as `h-(--control-height)` and
  `p-(--surface-padding)`, and round corners with the shape tokens, such as `rounded-(--control-radius)`.
- The feel, density and shape are set with `data-feel`, `data-density` and `data-shape` on `<html>`,
  or on one part of a page. Never per component. - Dashboard: current focus, capture status, today timeline, idle ratio, skipped windows. - Timeline: time-backed observations, diffs, OCR text, projects, and evidence. - Projects: inferred/active projects, thresholds, rules, and overrides. - Summaries: hourly/daily summaries with evidence links. - Chat: copilot with vector query, notes tools, MCP status, and citations. - Notes: note list/editor using shadcn components. - Settings: capture interval, skip rules, endpoints, retention, database, vector store, MCP servers. - Privacy/Data: retention, export, delete, skip-list audit.

## Development conventions

- Rust: format with `cargo fmt`, lint with `cargo clippy --all-targets --all-features -- -D warnings` where feasible.
- TypeScript: strict mode, no `any` unless justified, format/lint via repo config once added.
- SQL: one migration per change, reversible in intent, no destructive data changes without an explicit migration note.
- Errors: typed errors with context; log at boundaries, not in every helper.
- Tests: deterministic unit tests for diff/CCL, skip rules, config parsing, and time-window queries; integration tests with temporary databases where possible.
- Benchmarks: track capture/diff latency and memory; regressions that materially increase resource use must be justified.
- Documentation: keep `docs/` updated when behavior, config keys, schema, or privacy semantics change.

## Definition of done

A change is done only when:

1. Behavior matches this document and does not violate skip/privacy rules.
2. Data written is rich, time backed, and queryable.
3. Resource impact is measured or reasoned and remains minimal.
4. The smallest relevant checks pass (format, lint, typecheck, targeted tests).
5. UI changes are verified with shadcn-only components and Hyprland/Wayland constraints in mind.
6. Secrets are never committed or logged.
