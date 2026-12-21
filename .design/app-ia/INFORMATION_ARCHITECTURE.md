# Information Architecture: HyprRecal Desktop

Scope: whole-app IA for the native NSH desktop app (`apps/desktop-native`).
No design brief exists yet; this document is written from the existing UI code
and the answers to these structural decisions:

- Timeline is the primary view (about 80% of user time).
- Maximum navigation depth is two levels: top-level pages plus in-page tabs.
- Captures, summaries, chat, and notes are all growth areas and need explicit
  pagination, filtering, search, or archive patterns.

Current state: the app has a flat sidebar with eight pages (`Page::ALL`:
Dashboard, Timeline, Projects, Summaries, Chat, Notes, Settings,
Privacy / Data). Several settings are edited in two places (privacy in
Settings and Privacy / Data; summary and project-tracking settings in both
their pages and Settings). The target IA below reduces top-level navigation to
seven items, introduces in-page tabs, and gives every setting one owner.

## Site Map

The app is native and has no URL router. Paths below are stable logical view
keys derived from `Page` state plus tab state. They are shown in URL form for
reference and can back future deep links or tests.

- Timeline `timeline` (default landing)
  - Screenshot stage (changed-region overlays, hover/focus detail panel, full-frame viewer)
  - Activity inspector (collapsed/expanded disclosure)
    - Selected block
    - Selected run
    - Run description (view and edit)
    - Block events
  - Time bar (rolling 24-hour window, pinned at the bottom)
- Dashboard `dashboard`
  - Capture stats (captures today, changed, idle, skipped)
  - Today at a glance
  - Current focus
  - Daemon health
  - Recent events (latest 12)
- Projects `projects`
  - Inferred projects `projects/inferred`
  - Tracking rules `projects/rules`
    - Project tracking controls and save
    - Predefined rules
- Summaries `summaries`
  - Summary events `summaries/list`
  - Memory insights `summaries/memory`
  - Summary schedule `summaries/settings`
- Copilot `copilot`
  - Chat `copilot/chat`
  - Notes `copilot/notes`
- Privacy / Data `privacy`
  - Privacy & retention `privacy/rules`
  - Skip audit `privacy/audit`
  - Local data `privacy/local-data`
- Settings `settings`
  - Capture & diff `settings/capture`
  - Models & runtime `settings/models`
    - Local runtime
    - OCR models
    - Embedding models
    - Vector store
  - Automations `settings/automations`
    - Capture descriptions
    - Memory patterns
    - Links to Projects tracking rules and Summaries schedule
  - Integrations `settings/integrations`
    - Database
    - LLM
    - Chat tools
    - MCP servers
    - Web search
  - Desktop & daemon `settings/desktop-daemon`
    - Desktop settings and quick capture presets
    - Daemon and diagnostics

Settings sections that already have a dedicated owner page are not duplicated:

- Project tracking rules live only in `projects/rules`.
- Summary schedules live only in `summaries/settings`.
- Privacy, retention, skip rules, allow rules, and skip audit live only in
  `privacy`.
- Automations tab in Settings shows a short summary and a link to those
  owners.

## Navigation Model

- **Primary navigation**: seven items in the sidebar, in this order:
  1. Timeline
  2. Dashboard
  3. Projects
  4. Summaries
  5. Copilot
  6. Privacy / Data
  7. Settings

  Timeline is first and is the default selected page. Maximum primary items:
  seven.
- **Secondary navigation**: in-page tabs at the top of pages with more than
  one working surface: Projects, Summaries, Copilot, Privacy / Data, and
  Settings. Timeline and Dashboard keep a single vertical flow without tabs.
  Tab selection is page-owned state. A tab bar scrolls horizontally when it
  does not fit. Every tab has a stable key, keyboard arrow navigation, visible
  focus, and a role/name.
- **Utility navigation**: the top bar shows the current page label, last
  snapshot time (hidden in compact mode), Start daemon, and Refresh. The
  sidebar footer shows daemon running state (with pid) and the snapshot
  source. These stay global and do not move into tabs.
- **Compact navigation**: below 760 px window width the sidebar hides and a
  compact top header strip shows the app name plus the same seven primary
  items, scrolling horizontally. Pages stack content and tab bars scroll
  horizontally. Minimum usable window size stays 320 x 320 px.

## Content Hierarchy

### Timeline (primary, about 80% of time)
1. Screenshot stage -- the selected capture is the reason to open the app.
   Changed-region overlays, focus/hover extracted OCR text and details, and
   the retention notice when the original frame was not retained.
2. Time bar -- anchored at the bottom of the viewport; selects activity blocks
   in the rolling 24-hour window. Stays pinned in short windows.
3. Activity inspector -- one collapsible section holding selected block, run
   summary, description view/edit, and block events. Collapsed below the stage
   by default in compact windows.
4. Full-frame viewer -- modal opened from the stage.

### Dashboard
1. Today's capture stats -- quick health of recording.
2. Today at a glance -- rolling activity totals and status.
3. Current focus -- what the daemon observes now, including skip state.
4. Daemon health -- runtime and diagnostics summary.
5. Recent events -- last 12 events as a bounded table.

### Projects
1. Inferred projects tab -- confidence, threshold decision, reason, and
   timestamp per inference.
2. Tracking rules tab -- editable threshold, enable flags, schedule, and
   predefined rules with Save.

### Summaries
1. Summary events tab -- hourly/daily/weekly summaries with range, model, and
   linked evidence.
2. Memory insights tab -- advisory patterns with confidence and evidence.
3. Summary schedule tab -- enable flags, schedules, curation, and context
   limits with Save.

### Copilot
1. Chat tab -- conversation transcript, structured tool-call and tool-result
   cards, source/confidence display, input, Send, Clear. Chat occupies the
   main surface.
2. Notes tab -- notes list (select/new) on the left and the note editor on
   the right; stacks in compact mode. Save status is visible.

### Privacy / Data
1. Privacy & retention tab -- retention mode, require focus, built-in skip
   rules, fullscreen skip, retention and crop limits, skip patterns, extra
   skip rules, allow rules, Save.
2. Skip audit tab -- skipped observations, skipped today, distinct reasons,
   and reason table for the current event tail.
3. Local data tab -- data directory and config path, Export snapshot,
   confirmed Delete event log with warning copy.

### Settings
1. Capture & diff tab -- capture mode, smart intervals, screenshot command,
   focused-window capture, skip enforcement, idle debounce; diff algorithm,
   thresholds, padding, idle ratio, grayscale.
2. Models & runtime tab -- local runtime card, OCR and embedding sections
   with their local model dropdown and model cards with Download/Cancel/Delete,
   and the vector store section.
3. Automations tab -- capture descriptions schedule and memory pattern
   parameters; links to Projects rules and Summaries schedule.
4. Integrations tab -- database, LLM, chat tools, MCP servers, web search.
5. Desktop & daemon tab -- desktop preferences, quick capture presets,
   daemon socket/path/log settings, diagnostics.

Every Settings page keeps the global status banner, config load note, and
Save config / Reload / Refresh snapshot action row above the tabs.

## User Flows

### Recall recent work (default path)
1. User opens the app and lands on Timeline.
2. Time bar shows the rolling 24-hour activity window with block status.
3. User selects a block on the time bar or navigates with previous/next.
   - If the block has captures, stage loads the selected run.
   - If the original frame was not retained, stage shows retained regions on
     the original geometry plus a retention notice.
4. User hovers or focuses a changed region to inspect its OCR text and
   capture details.
   - If the user activates the full-frame control, the screenshot viewer
     modal opens and closes on Escape or backdrop.
5. User expands Activity to read run summary, edit or save a description, and
   scan block events.

### Inspect a capture's OCR and metadata
1. User hovers/focuses a region block on the screenshot stage.
2. Stage blurs the background and shows the region detail panel with
   extracted text and capture details.
3. User moves to another region or leaves the block to restore the stage.

### Review inferred projects
1. User navigates to Projects (default tab: Inferred projects).
2. User scans cards with confidence, accepted/below-threshold tags, reason,
   and timestamp.
3. To tune inference, user opens Tracking rules, edits threshold/flags/rules,
   selects Save project settings, and reads the status banner.
   - If validation fails, the status banner reports the error and no reload
     is signaled.

### Review summaries and insights
1. User navigates to Summaries (default tab: Summary events).
2. User reads summary cards; switches to Memory insights for advisory
   patterns and evidence.
3. To change schedule or curation, user opens Summary schedule, edits fields,
   and saves.

### Ask the copilot
1. User navigates to Copilot (default tab: Chat).
2. User types a question and selects Send.
3. The transcript shows the user turn, structured tool-call cards, tool
   results, and the assistant reply with sources/confidence.
   - If the model requests more than the tool-round limit, the transcript
     shows the tool-limit reply.
   - If the request fails, the dangling user turn is rolled back and an error
     appears above the input.
4. User can Clear the conversation. Tool calls obey `chat.allowed_tools`; MCP
   tools are HTTPS-only by default.

### Write a note
1. User opens Copilot then the Notes tab, or selects New note.
2. User selects an existing note or creates one; edits title and content.
3. User saves; the note store increments the version and the banner reports
   the result. The copilot can read and update notes through its tools when
   allowed.

### Audit privacy and manage local data
1. User navigates to Privacy / Data (default tab: Privacy & retention).
2. User reviews the current skip policy and retention mode; edits rules and
   selects Save privacy settings.
3. User opens Skip audit to inspect skip reasons and counts from the recent
   event tail.
4. User opens Local data to Export snapshot, or selects Delete event log and
   then Confirm delete log. Delete is irreversible and warns to stop the
   daemon first.

### Manage a local model
1. User navigates to Settings then Models & runtime.
2. User reads each model card: disk use, estimated RAM, threads, GPU and
   quality notes, state.
3. User selects Download, Cancel, or Delete.
   - Accepted actions return 202 and the card state updates.
   - Unknown models/conflicts show 409; bad bodies show 400; no manager
     shows 503.
4. When the daemon is down, the card shows local measurement of `models/`
   only, without download actions.

### First run or daemon down
1. User opens the app; an embedded daemon starts unless disabled.
2. If the daemon is unavailable, Timeline/Dashboard show snapshot empty or
   error states, the sidebar footer shows Daemon: stopped/unknown, and Start
   daemon in the top bar is available.
3. User selects Start daemon and Refresh; resources reload.

## Naming Conventions

| Concept | Label in UI | Notes |
|---------|-------------|-------|
| Focused window record | Focus | Use "Current focus" on Dashboard; never "window info" |
| One screenshot processing pass | Capture | "Captures today"; "run" only for internal id label "Capture run" |
| Activity block on time bar | Block | "Selected block", "Block events"; consistent with activity bar |
| Time-backed extract | Event | "Recent events", "Summary events", "Skip audit" |
| LLM time summary | Summary | "Summary events", "Summary schedule" |
| Inferred project result | Inferred project | "Project inference" only in settings copy if needed |
| Heuristic pattern output | Memory insight | "Memory insights"; "Memory patterns" for the setting |
| Copilot conversation | Chat | Top-level page is Copilot; tab is Chat |
| User notes | Notes | Never "documents" |
| Skip configuration | Skip rules / Allow rules | Keep "Extra skip rules" for custom rules |
| How many days log/crops live | Retention | "Retention mode", "Retention days", "Crop TTL" |
| Downloaded local model | Local model | Runtime card is "Local runtime" |

## Component Reuse Map

| Component | Used on | Behavior differences |
|-----------|---------|----------------------|
| `app_shell` / sidebar / compact header | All pages | Sidebar under 760 px swaps to compact horizontal header strip |
| `top_bar` | All pages | Page label, snapshot time, Start daemon, Refresh; hides secondary copy in compact mode |
| `heading` | All pages | Page title and one-line description |
| `status_banner` / `config_note` | Projects, Summaries, Notes, Settings, Privacy / Data | Shows save/validation outcome; config load issues on Settings |
| `panel` / `subtle_panel` | Dashboard, Projects, Summaries, Chat, Notes, Settings, Privacy / Data | Sections; subtle panels for cards inside |
| `section_title` | All content pages | Section headers inside panels |
| `stat_tile` / `stat_tile_hint` | Dashboard, Privacy / Data skip audit | Metrics with label and hint |
| `table_shell` | Dashboard recent events, Privacy / Data skip audit | Fixed columns, horizontal scroll |
| `tag` / `chip` / `meter` | Timeline details, Dashboard, Projects, Summaries, Privacy / Data | Status/confidence/percentage display |
| `empty_state` | All data panels | Title + hint when resource is empty, loading, or unavailable |
| `disclosure` | Timeline Activity inspector | Expand/collapse secondary inspector |
| `modal_overlay` | Timeline full-frame viewer | Escape/backdrop close |
| New `Tabs` component | Projects, Summaries, Copilot, Privacy / Data, Settings | Horizontal scrollable tab bar, keyboard arrows, role/name, visible focus |
| Shared form controls (`draft_field`, `draft_toggle`, `draft_segmented`, `draft_number_field`, `draft_list_field`) | Settings tabs, Projects rules, Summaries settings, Privacy rules | Typed config editing; secrets redacted |
| `List` / virtualized list | Growth areas: summary cards, project cards, notes list, activity events | Use for collections that can grow; keep bounded panels for tiny lists |

## Content Growth Plan

### Captures and Timeline
- Current state: snapshot carries a bounded recent-event tail (maximum 2,000
  events) and a rolling 24-hour activity window. Timeline shows only that
  window.
- Growth accommodation: keep the time bar as the primary range navigator and
  add explicit history controls in the Timeline header: previous/next day,
  jump-to-date, and a filtered list view of captures for the selected range.
- Search and filter: filter by app class, project, status (captured, idle,
  skipped, pending), and changed-region presence. Search OCR text through the
  same bounded query path used by chat (`search_captures`).
- Paging: never load unbounded runs into the stage; page capture lists in
  bounded batches and load media/details for the selected run only.
- Retention: crops expire by TTL; frames are deleted by curation/tombstones
  and retention cleanup. Missing originals keep the retention notice and map
  retained regions on original geometry.
- Empty/loading: bounded snapshot states remain; the stage never renders a
  crop as a fallback full frame.

### Summaries (and memory insights)
- Current state: panels show at most 30 summary cards, 5 memory insight
  cards, and 40 project inference cards, newest first, from the snapshot tail.
- Growth accommodation: switch card collections to paginated or virtualized
  lists with an explicit "Load more" or page control; do not silently truncate.
- Filtering and search: filter summaries by period (hourly/daily/weekly) and
  date range; search summary text and model name. Filter memory insights by
  date and confidence; group by evidence run.
- Archive: retention pruning deletes old events; the UI shows the retained
  range and an empty state when older data is gone.
- Settings: the schedule tab stays a fixed-size form.

### Chat
- Current state: transcript is persisted to `chat_history.json`, bounded to
  200 messages in model context; UI scrolls one conversation.
- Growth accommodation: introduce conversation sessions with a session list
  (virtualized) plus a single active transcript. Each session shows title,
  updated time, and message count.
- Pagination: load older messages of a session in bounded pages.
- Search: search across saved conversations by message text.
- Archive/delete: archive or delete a session with confirmation; Clear clears
  the active session only. Context sent to the model stays bounded by
  `chat.max_context_chars`.

### Notes
- Current state: notes live in `notes.json`, versioned on save; list displays
  up to 100 items and scrolls.
- Growth accommodation: replace the fixed 100-item slice with a virtualized
  list with pagination or incremental loading, and add a search field for
  title and content plus filters by project and updated date.
- Version history: saving increments `version`; expose prior versions in a
  read-only sheet when growth makes rollback useful.
- Archive/delete: confirmed delete or archive, with deleted notes excluded
  from chat tool results.
- Editor remains a single-draft form owned by the Notes tab.

## URL Strategy

This is a native app without HTTP URLs. Logical paths are used for tests,
state restoration, and future deep links.

- Pattern: `<top-level-page>[/<tab>]`, with flat slugs, for example
  `timeline`, `projects/rules`, `summaries/memory`, `copilot/notes`,
  `privacy/audit`, `settings/models`.
- Dynamic segments: no dynamic path segments. Selected entities use state or
  query keys: `run=<run_id>`, `block=<block_id>`, `note=<note_id>`,
  `session=<session_id>`, `time=<utc-ms>`.
- Query parameters for growth views: `q=<search>`, `from=<utc-ms>`,
  `to=<utc-ms>`, `status=<status>`, `period=<hourly|daily|weekly>`,
  `page=<n>`.
- Defaults: each page opens on its first tab. Timeline is the default page on
  launch. Tab keys are stable strings and must not change when labels change.
- In-app routing: `Page` remains the top-level enum (updated to the seven
  items); active tab and selected entity ids are page-owned signals, not
  global state.
