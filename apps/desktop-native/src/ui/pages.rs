//! App pages rendered with NSH native components.
//!
//! No page prints raw event or config JSON: events are projected into badges,
//! tables and prose summaries, and configuration is edited through typed
//! controls bound to the structured config draft.

use std::collections::BTreeMap;

use nsh_base::theme;
use nsh_core::{element::ImageSrc, prelude::*};
use serde_json::Value;

use crate::backend::AppState;
use crate::backend::health::HealthLevel;
use crate::ui::components::{
    Tone, caption, chip, danger_button, danger_button_dyn, draft_field, draft_list_field,
    draft_number_field, draft_segmented, draft_toggle, empty_state, field, form_field, heading,
    info_row, json_bool, json_get, json_str, kv_row, meter, muted, panel, primary_button,
    secondary_button, section_title, stat_tile, status_banner, subtle_panel, table_shell, tag,
    tag_dyn,
};
use crate::ui::events::{
    event_tone, find_capture_run, kind as event_kind, kind_label, llm_text, local_time,
    payload as event_payload, project_fields, skipped_reason, summarize_event, summary_text,
    time as event_time, truncate,
};

const KIND_ADAPTER: &[(&str, &str)] = &[("local", "Local"), ("http", "HTTP")];

const RETENTION_OPTIONS: &[(&str, &str)] = &[
    ("off", "Off"),
    ("hash_only", "Hash only"),
    ("cropped_diff", "Cropped diff"),
    ("curated", "Curated originals"),
    ("full_frame", "Full frame"),
];

const CAPTURE_MODE_OPTIONS: &[(&str, &str)] =
    &[("interval", "Interval"), ("smart", "Smart events")];

const WEB_SEARCH_PROVIDERS: &[(&str, &str)] = &[
    ("brave", "Brave"),
    ("tavily", "Tavily"),
    ("custom", "Custom JSON"),
];

fn health_tag(level: HealthLevel) -> (String, Tone) {
    match level {
        HealthLevel::Ok => ("OK".into(), Tone::Success),
        HealthLevel::Degraded => ("Degraded".into(), Tone::Warning),
        HealthLevel::Error => ("Error".into(), Tone::Danger),
        HealthLevel::Unknown => ("Unknown".into(), Tone::Neutral),
    }
}

fn config_note(error: Signal<Option<String>>, prefix: &'static str) -> impl IntoElement {
    dynamic(move || match error.get() {
        Some(error) => subtle_panel(
            view()
                .flex_col()
                .gap(px(4.0))
                .child(tag("Config error", Tone::Danger))
                .child(text(format!("{prefix}: {error}")).text_size(px(12.0))),
        )
        .into_element(),
        None => view().into_element(),
    })
}

fn stat_tile_hint(
    label: &'static str,
    hint: &'static str,
    snapshot: Resource<Option<crate::backend::snapshot::UiSnapshot>, String>,
    key: &'static str,
) -> impl IntoElement {
    stat_tile(
        label,
        move || {
            snapshot
                .get()
                .flatten()
                .and_then(|s| s.dashboard.get("today")?.get(key)?.as_u64())
                .unwrap_or(0)
                .to_string()
        },
        move || hint.to_string(),
    )
}

// ---------------------------------------------------------------------------
// Dashboard
// ---------------------------------------------------------------------------

pub fn dashboard(state: AppState) -> impl IntoElement {
    let snap = state.snapshot;
    let focus = state.snapshot;
    let health = state.health;
    let health_list = state.health;
    let recent = state.snapshot;
    let ratio = state.snapshot;
    let ratio_label = state.snapshot;
    let date = state.snapshot;

    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Dashboard",
            "Today's capture activity, current focus, daemon health and recent events.",
        ))
        .child(
            view()
                .flex_row()
                .gap(px(12.0))
                .flex_wrap()
                .child(stat_tile_hint(
                    "Captures today",
                    "capture runs recorded",
                    snap,
                    "captures",
                ))
                .child(stat_tile_hint(
                    "Changed",
                    "meaningful screen diffs",
                    snap,
                    "changed",
                ))
                .child(stat_tile_hint(
                    "Idle",
                    "frames below diff threshold",
                    snap,
                    "idle",
                ))
                .child(stat_tile_hint(
                    "Skipped",
                    "privacy/skip rules enforced",
                    snap,
                    "skipped",
                ))
                .child(stat_tile_hint(
                    "Errors",
                    "daemon or inference errors",
                    snap,
                    "errors",
                )),
        )
        .child(panel(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(section_title("Today at a glance"))
                        .child(tag_dyn(
                            move || {
                                date.get()
                                    .flatten()
                                    .and_then(|s| {
                                        s.dashboard
                                            .get("today")?
                                            .get("date")?
                                            .as_str()
                                            .map(str::to_string)
                                    })
                                    .unwrap_or_else(|| "—".into())
                            },
                            || Tone::Neutral,
                        )),
                )
                .child(
                    view()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            view()
                                .flex_row()
                                .justify_between()
                                .child(
                                    text("Idle ratio")
                                        .text_size(px(11.0))
                                        .text_color(move || theme().muted_foreground),
                                )
                                .child(
                                    text(move || {
                                        ratio_label
                                            .get()
                                            .flatten()
                                            .and_then(|s| {
                                                s.dashboard.get("today")?.get("idleRatio")?.as_f64()
                                            })
                                            .map(|r| format!("{:.0}%", r * 100.0))
                                            .unwrap_or_else(|| "—".into())
                                    })
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD),
                                ),
                        )
                        .child(meter(
                            move || {
                                ratio
                                    .get()
                                    .flatten()
                                    .and_then(|s| {
                                        s.dashboard.get("today")?.get("idleRatio")?.as_f64()
                                    })
                                    .map(|r| (r * 100.0) as f32)
                                    .unwrap_or(0.0)
                            },
                            Tone::Accent,
                        )),
                ),
        ))
        .child(panel(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(section_title("Current focus"))
                .child(dynamic(move || {
                    let Some(focus) = focus
                        .get()
                        .flatten()
                        .and_then(|s| s.dashboard.get("currentFocus").cloned())
                        .filter(|f| !f.is_null())
                    else {
                        return empty_state(
                            "No focus observation yet",
                            "Start the Hyprland daemon to record the focused window.",
                        )
                        .into_element();
                    };
                    let mut rows = focus
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("Untitled window")
                        .to_string();
                    if rows.trim().is_empty() {
                        rows = "Untitled window".into();
                    }
                    let class = focus
                        .get("class")
                        .and_then(Value::as_str)
                        .unwrap_or("—")
                        .to_string();
                    let workspace = focus.get("workspace").and_then(Value::as_i64).unwrap_or(0);
                    let monitor = focus.get("monitor").and_then(Value::as_i64).unwrap_or(0);
                    let observed = focus
                        .get("observedAt")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let skipped = focus
                        .get("skipped")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let reason = focus
                        .get("skipReason")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let title = rows;
                    view()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .flex_wrap()
                                .child(
                                    text(title)
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(move || theme().foreground),
                                )
                                .child(tag(
                                    if skipped { "Skipped window" } else { "Active" },
                                    if skipped {
                                        Tone::Warning
                                    } else {
                                        Tone::Success
                                    },
                                )),
                        )
                        .child(
                            view()
                                .flex_row()
                                .gap(px(6.0))
                                .flex_wrap()
                                .items_center()
                                .child(chip(format!("App: {class}")))
                                .child(chip(format!("Workspace {workspace}")))
                                .child(chip(format!("Monitor {monitor}")))
                                .child(chip(format!("Observed {}", local_time(&observed)))),
                        )
                        .when(!reason.is_empty(), |v| {
                            v.child(subtle_panel(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(tag("Skip reason", Tone::Warning))
                                    .child(text(reason).text_size(px(12.0))),
                            ))
                        })
                        .into_element()
                })),
        ))
        .child(panel(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(section_title("Daemon health"))
                        .child(tag_dyn(
                            move || match health.get().flatten() {
                                Some(h) if h.daemon_running => "Running".into(),
                                Some(_) => "Stopped".into(),
                                None => "Unknown".into(),
                            },
                            move || match health.get().flatten() {
                                Some(h) if h.daemon_running => Tone::Success,
                                Some(_) => Tone::Danger,
                                None => Tone::Neutral,
                            },
                        )),
                )
                .child(dynamic(move || {
                    let Some(h) = health_list.get().flatten() else {
                        return empty_state(
                            "No health data yet",
                            if health_list.loading() {
                                "Checking daemon components…"
                            } else {
                                "Health checks have not run."
                            },
                        )
                        .into_element();
                    };
                    let checked = local_time(&h.checked_at);
                    view()
                        .flex_col()
                        .gap(px(6.0))
                        .children(h.components.into_iter().map(|component| {
                            let (level, tone) = health_tag(component.level);
                            let detail = component
                                .detail
                                .clone()
                                .unwrap_or_else(|| "No recent issues".into());
                            subtle_panel(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .flex_wrap()
                                    .child(tag(level, tone))
                                    .child(
                                        text(component.label)
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(move || theme().foreground),
                                    )
                                    .child(
                                        text(detail)
                                            .text_size(px(11.0))
                                            .text_color(move || theme().muted_foreground),
                                    ),
                            )
                        }))
                        .child(muted(move || format!("Checked at {checked}")))
                        .into_element()
                })),
        ))
        .child(panel(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(section_title("Recent events"))
                .child(dynamic(move || {
                    let Some(s) = recent.get().flatten() else {
                        return empty_state(
                            "No snapshot yet",
                            "Waiting for the daemon snapshot or local event log.",
                        )
                        .into_element();
                    };
                    if s.events.is_empty() {
                        return empty_state(
                            "No events yet",
                            "Captured activity will appear here as time-backed events.",
                        )
                        .into_element();
                    }
                    let rows: Vec<Vec<AnyElement>> = s
                        .events
                        .iter()
                        .rev()
                        .take(12)
                        .map(|event| {
                            let kind = event_kind(event).to_string();
                            let payload = event_payload(event).clone();
                            let when = local_time(event_time(event));
                            let summary = summarize_event(&kind, &payload);
                            vec![
                                text(when)
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground)
                                    .into_element(),
                                tag(kind_label(&kind), event_tone(&kind, &payload)).into_element(),
                                text(summary).text_size(px(11.0)).into_element(),
                            ]
                        })
                        .collect();
                    table_shell(&["Time", "Event", "Summary"], &[150.0, 140.0, 0.0], rows)
                })),
        ))
}

// ---------------------------------------------------------------------------
// Timeline
// ---------------------------------------------------------------------------

pub fn timeline(state: AppState) -> impl IntoElement {
    let runs = state.snapshot;
    let overview = state.snapshot;
    let pick_state = state.clone();
    let events = state.snapshot;
    let selected = state.selected_run_id;
    let selected_meta = state.selected_run_id;
    let snapshot_meta = state.snapshot;
    let crops = state.run_crops;
    let description = state.run_description;
    let save = state.clone();
    let descriptions = state.descriptions;
    let saved_selected = state.selected_run_id;

    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Timeline",
            "Time-backed daemon events, newest first. Pick a capture run to view its cropped changed regions and description.",
        ))
        .child(dynamic(move || {
            let Some(snapshot) = overview.get().flatten() else {
                return super::activity::activity_panel(None);
            };
            super::activity::activity_panel(Some(&snapshot.activity))
        }))
        .child(panel(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(section_title("Capture runs"))
                .child(dynamic(move || {
                    let Some(s) = runs.get().flatten() else {
                        return empty_state("No snapshot yet", "Waiting for the daemon snapshot or local event log.")
                            .into_element();
                    };
                    let mut seen: Vec<String> = Vec::new();
                    let mut cards: Vec<AnyElement> = Vec::new();
                    for event in s.events.iter().rev() {
                        if event_kind(event) != "capture_run" {
                            continue;
                        }
                        let payload = event_payload(event);
                        // The daemon writes `id`; older/adapted records use `run_id`.
                        let run_id = payload
                            .get("run_id")
                            .or_else(|| payload.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        if run_id.is_empty() || seen.contains(&run_id) {
                            continue;
                        }
                        seen.push(run_id.clone());
                        let status = payload.get("status").and_then(Value::as_str).unwrap_or("unknown").to_string();
                        let when = local_time(event_time(event));
                        let summary = summarize_event("capture_run", payload);
                        let tone = event_tone("capture_run", payload);
                        let click = pick_state.clone();
                        let target = run_id.clone();
                        let shortened = truncate(&run_id, 18);
                        cards.push(
                            subtle_panel(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .child(
                                        view()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .child(
                                                view()
                                                    .flex_row()
                                                    .gap(px(6.0))
                                                    .items_center()
                                                    .flex_wrap()
                                                    .child(tag(status.clone(), tone))
                                                    .child(chip(shortened))
                                                    .child(chip(when)),
                                            )
                                            .child(
                                                text(summary)
                                                    .text_size(px(12.0))
                                                    .text_color(move || theme().foreground),
                                            ),
                                    )
                                    .child(secondary_button("Open", move || click.select_run(target.clone()))),
                            )
                            .into_element(),
                        );
                        if cards.len() >= 30 {
                            break;
                        }
                    }
                    if cards.is_empty() {
                        return empty_state("No capture runs yet", "Runs recorded by the daemon will appear here.")
                            .into_element();
                    }
                    view().flex_col().gap(px(6.0)).children(cards).into_element()
                })),
        ))
        .child(panel(
            view()
                .flex_col()
                .gap(px(10.0))
                .child(section_title("Changed regions"))
                .child(dynamic(move || {
                    let Some(run_id) = selected_meta.get() else {
                        return empty_state("No capture run selected", "Choose a run above to inspect crops and edit its description.")
                            .into_element();
                    };
                    let Some(s) = snapshot_meta.get().flatten() else {
                        return empty_state("No snapshot yet", "Waiting for the local event log.")
                            .into_element();
                    };
                    let Some(event) = find_capture_run(&s.events, &run_id) else {
                        return empty_state("Capture run not found", "The selected run is no longer in the event log tail.")
                            .into_element();
                    };
                    let payload = event_payload(event);
                    let status = payload.get("status").and_then(Value::as_str).unwrap_or("unknown").to_string();
                    let summary = summarize_event("capture_run", payload);
                    let when = local_time(event_time(event));
                    let tone = event_tone("capture_run", payload);
                    subtle_panel(
                        view()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .flex_wrap()
                                    .child(tag(status, tone))
                                    .child(chip(truncate(&run_id, 22)))
                                    .child(chip(when)),
                            )
                            .child(text(summary).text_size(px(12.0))),
                    )
                    .into_element()
                }))
                .child(dynamic(move || {
                    if let Some(selected_id) = selected.get() {
                        let _ = selected_id;
                    }
                    if let Some(error) = crops.error() {
                        return view()
                            .flex_col()
                            .gap(px(4.0))
                            .child(empty_state(
                                "Crops unavailable",
                                "Check the local data directory for stored crop images.",
                            ))
                            .child(text(format!("Detail: {error}")).text_size(px(11.0)))
                            .into_element();
                    }
                    let list = crops.get().unwrap_or_default();
                    if list.is_empty() {
                        return empty_state(
                            "No crop images",
                            if crops.loading() { "Loading crops…" } else { "No crop images are stored for this run." },
                        )
                        .into_element();
                    }
                    view()
                        .flex_col()
                        .gap(px(10.0))
                        .children(list.into_iter().map(|crop| {
                            let index_tag = format!("#{}", crop.index + 1);
                            let dims = format!("{}×{}", crop.width, crop.height);
                            let size = format!("{} KB", crop.bytes / 1024);
                            subtle_panel(
                                view()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .flex_wrap()
                                            .child(tag(index_tag, Tone::Accent))
                                            .child(chip(dims))
                                            .child(chip(size)),
                                    )
                                    .child(
                                        image(ImageSrc::from(crop.path))
                                            .max_h(px(300.0))
                                            .rounded(move || theme().radius)
                                            .border(px(1.0))
                                            .border_color(move || theme().border),
                                    ),
                            )
                        }))
                        .into_element()
                }))
                .child(
                    view()
                        .flex_col()
                        .gap(px(6.0))
                        .child(section_title("Run description"))
                        .child(dynamic(move || {
                            let saved = saved_selected
                                .get()
                                .and_then(|id| descriptions.get().and_then(|map| map.get(&id).cloned()));
                            match saved {
                                Some(desc) => {
                                    let updated = desc.updated_at.clone();
                                    let source = match desc.source {
                                        crate::backend::captures::DescriptionSource::User => "User",
                                        crate::backend::captures::DescriptionSource::Ai => "AI",
                                        crate::backend::captures::DescriptionSource::Ocr => "OCR",
                                    };
                                    subtle_panel(
                                        view()
                                            .flex_col()
                                            .gap(px(5.0))
                                            .child(
                                                view()
                                                    .flex_row()
                                                    .gap(px(6.0))
                                                    .items_center()
                                                    .flex_wrap()
                                                    .child(tag("Saved description", Tone::Success))
                                                    .child(tag(source, Tone::Neutral))
                                                    .child(muted(move || format!("Updated {}", local_time(&updated)))),
                                            )
                                            .child(text(desc.description).text_size(px(13.0))),
                                    )
                                    .into_element()
                                }
                                None => empty_state(
                                    "No saved description for this run",
                                    "Write a description below and save it with the run.",
                                )
                                .into_element(),
                            }
                        }))
                        .child(field(description, true).min_h(px(76.0)).placeholder("Describe what changed in this run"))
                        .child(primary_button("Save description", move || save.save_run_description())),
                ),
        ))
        .child(panel(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(section_title("Events"))
                .child(dynamic(move || {
                    let Some(s) = events.get().flatten() else {
                        return empty_state("No snapshot yet", "Waiting for the daemon snapshot or local event log.")
                            .into_element();
                    };
                    if s.events.is_empty() {
                        return empty_state("No events yet", "Events appear as the daemon captures and processes frames.")
                            .into_element();
                    }
                    let rows: Vec<Vec<AnyElement>> = s
                        .events
                        .iter()
                        .rev()
                        .take(120)
                        .map(|event| {
                            let kind = event_kind(event).to_string();
                            let payload = event_payload(event).clone();
                            let when = local_time(event_time(event));
                            let summary = summarize_event(&kind, &payload);
                            vec![
                                text(when).text_size(px(11.0)).text_color(move || theme().muted_foreground).into_element(),
                                tag(kind_label(&kind), event_tone(&kind, &payload)).into_element(),
                                text(summary).text_size(px(11.0)).into_element(),
                            ]
                        })
                        .collect();
                    table_shell(&["Time", "Event", "Summary"], &[150.0, 150.0, 0.0], rows)
                })),
        ))
}

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

pub fn project_tracking_controls(draft: Signal<Value>) -> AnyElement {
    let summary = view()
        .flex_row()
        .gap(px(12.0))
        .flex_wrap()
        .child(draft_number_field(
            draft,
            &["project_tracking", "threshold"],
            "Confidence threshold (0–1)",
            Some("Inferred projects below this confidence are not accepted automatically."),
            false,
        ))
        .child(draft_number_field(
            draft,
            &["project_tracking", "inference_interval_secs"],
            "Inference interval (seconds)",
            Some("How often the job infers the active project."),
            true,
        ));
    view()
        .flex_col()
        .gap(px(8.0))
        .child(draft_toggle(
            draft,
            &["project_tracking", "enabled"],
            "Project tracking enabled",
            Some("Infer and record the active project from observed context."),
        ))
        .child(draft_toggle(
            draft,
            &["project_tracking", "ai_enabled"],
            "AI inference",
            Some("Use the configured LLM endpoint for project inference."),
        ))
        .child(summary)
        .child(section_title("Predefined rules"))
        .child(dynamic(move || {
            let rules = json_get(&draft.get(), &["project_tracking", "predefined_rules"])
                .as_array()
                .cloned()
                .unwrap_or_default();
            if rules.is_empty() {
                return empty_state(
                    "No predefined project rules",
                    "Rules map app classes, window titles or workspaces to projects before AI inference.",
                )
                .into_element();
            }
            view()
                .flex_col()
                .gap(px(6.0))
                .children(rules.iter().take(40).map(|rule| {
                    let name = rule
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Unnamed rule")
                        .to_string();
                    let priority = rule.get("priority").and_then(Value::as_i64).unwrap_or(0);
                    let workspace = rule
                        .get("workspace")
                        .and_then(Value::as_i64)
                        .map(|w| format!("Workspace {w}"));
                    let class_regex = rule.get("class_regex").and_then(Value::as_str).unwrap_or("").to_string();
                    let title_regex = rule.get("title_regex").and_then(Value::as_str).unwrap_or("").to_string();
                    let mut chips: Vec<AnyElement> = vec![chip(format!("Priority {priority}"))];
                    if let Some(workspace) = workspace {
                        chips.push(chip(workspace));
                    }
                    if !class_regex.is_empty() {
                        chips.push(chip(format!("Class /{class_regex}/")));
                    }
                    if !title_regex.is_empty() {
                        chips.push(chip(format!("Title /{title_regex}/")));
                    }
                    subtle_panel(
                        view()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                text(name)
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(move || theme().foreground),
                            )
                            .child(view().flex_row().flex_wrap().gap(px(5.0)).children(chips)),
                    )
                }))
                .into_element()
        }))
        .into_element()
}

pub fn projects(state: AppState) -> impl IntoElement {
    let events = state.snapshot;
    let draft = state.config_draft;
    let save = state.clone();
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Projects",
            "Inferred projects recorded by the daemon's job pipeline, plus the project-tracking rules and threshold.",
        ))
        .child(status_banner(state.save_status))
        .child(panel(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(section_title("Inferred projects"))
                .child(dynamic(move || {
                    let Some(s) = events.get().flatten() else {
                        return empty_state("No snapshot yet", "Waiting for the daemon snapshot or local event log.")
                            .into_element();
                    };
                    let mut cards: Vec<AnyElement> = Vec::new();
                    for event in s.events.iter().rev() {
                        if event_kind(event) != "project_inference" {
                            continue;
                        }
                        let payload = event_payload(event);
                        let fields = project_fields(payload);
                        let when = event_time(event).to_string();
                        let confidence = fields.confidence * 100.0;
                        let threshold = fields.threshold * 100.0;
                        let tone = if fields.accepted { Tone::Success } else { Tone::Warning };
                        let accepted_label = if fields.accepted {
                            format!("Accepted · threshold {threshold:.0}%")
                        } else {
                            format!("Below threshold · {threshold:.0}%")
                        };
                        let reason = if fields.reason.trim().is_empty() {
                            "No reason recorded.".into()
                        } else {
                            fields.reason.clone()
                        };
                        let name = fields.name.clone();
                        cards.push(
                            subtle_panel(
                                view()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .flex_wrap()
                                            .child(
                                                text(name)
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(move || theme().foreground),
                                            )
                                            .child(
                                                view()
                                                    .flex_row()
                                                    .gap(px(6.0))
                                                    .items_center()
                                                    .child(tag(format!("{confidence:.0}%"), tone))
                                                    .child(tag(accepted_label, tone)),
                                            ),
                                    )
                                    .child(meter(move || confidence, tone))
                                    .child(
                                        text(reason)
                                            .text_size(px(12.0))
                                            .text_color(move || theme().foreground),
                                    )
                                    .child(muted(move || format!("Recorded {}", local_time(&when)))),
                            )
                            .into_element(),
                        );
                        if cards.len() >= 40 {
                            break;
                        }
                    }
                    if cards.is_empty() {
                        return empty_state(
                            "No project inferences yet",
                            "Enable project tracking and configure the LLM endpoint to infer active projects.",
                        )
                        .into_element();
                    }
                    view().flex_col().gap(px(8.0)).children(cards).into_element()
                })),
        ))
        .child(panel(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(section_title("Project tracking settings"))
                .child(when(move || !draft.get().is_null(), move || {
                    project_tracking_controls(draft)
                }))
                .child(primary_button("Save project settings", move || save.save_config())),
        ))
}

// ---------------------------------------------------------------------------
// Summaries
// ---------------------------------------------------------------------------

pub fn summaries(state: AppState) -> impl IntoElement {
    let events = state.snapshot;
    let insights = state.snapshot;
    let draft = state.config_draft;
    let save = state.clone();
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Summaries",
            "Hourly and daily summaries produced by the daemon's scheduled LLM jobs, with time ranges and model metadata.",
        ))
        .child(status_banner(state.save_status))
        .child(panel(
            view()
                .flex_col()
                .gap(px(10.0))
                .child(section_title("Summary events"))
                .child(dynamic(move || {
                    let Some(s) = events.get().flatten() else {
                        return empty_state("No snapshot yet", "Waiting for the daemon snapshot or local event log.")
                            .into_element();
                    };
                    let mut cards: Vec<AnyElement> = Vec::new();
                    for event in s.events.iter().rev() {
                        if event_kind(event) != "summary" {
                            continue;
                        }
                        let payload = event_payload(event);
                        let period = payload.get("period").and_then(Value::as_str).unwrap_or("summary").to_string();
                        let tone = if period == "daily" { Tone::Success } else { Tone::Accent };
                        let body = summary_text(payload);
                        let when = event_time(event).to_string();
                        let starts_at = payload.get("starts_at").or_else(|| payload.get("startsAt")).and_then(Value::as_str).unwrap_or("").to_string();
                        let ends_at = payload.get("ends_at").or_else(|| payload.get("endsAt")).and_then(Value::as_str).unwrap_or("").to_string();
                        let project = payload
                            .get("project_id")
                            .or_else(|| payload.get("projectId"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let model = payload
                            .get("model")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let prompt_version = payload
                            .get("prompt_version")
                            .or_else(|| payload.get("promptVersion"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let tokens = payload
                            .get("token_usage")
                            .or_else(|| payload.get("tokenUsage"))
                            .map(|usage| match usage {
                                Value::Number(n) => format!("{n} tokens"),
                                Value::Object(map) => map
                                    .get("total_tokens")
                                    .or_else(|| map.get("totalTokens"))
                                    .and_then(Value::as_u64)
                                    .map(|n| format!("{n} tokens"))
                                    .unwrap_or_else(|| "tokens recorded".into()),
                                _ => "tokens recorded".into(),
                            });
                        let mut chips: Vec<AnyElement> = vec![chip(format!("Recorded {}", local_time(&when)))];
                        if !starts_at.is_empty() || !ends_at.is_empty() {
                            chips.push(chip(format!(
                                "{} → {}",
                                local_time(&starts_at),
                                local_time(&ends_at)
                            )));
                        }
                        if !project.is_empty() {
                            chips.push(chip(format!("Project {}", truncate(&project, 18))));
                        }
                        if !model.is_empty() {
                            chips.push(chip(format!("Model {model}")));
                        }
                        if !prompt_version.is_empty() {
                            chips.push(chip(format!("Prompt {prompt_version}")));
                        }
                        if let Some(tokens) = tokens {
                            chips.push(chip(tokens));
                        }
                        cards.push(
                            subtle_panel(
                                view()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .flex_wrap()
                                            .child(tag(period.clone(), tone))
                                            .children(chips),
                                    )
                                    .child(
                                        text(body)
                                            .text_size(px(13.0))
                                            .text_color(move || theme().foreground),
                                    ),
                            )
                            .into_element(),
                        );
                        if cards.len() >= 30 {
                            break;
                        }
                    }
                    if cards.is_empty() {
                        return empty_state(
                            "No summaries yet",
                            "Enable hourly or daily summaries and configure the LLM endpoint.",
                        )
                        .into_element();
                    }
                    view().flex_col().gap(px(8.0)).children(cards).into_element()
                })),
        ))
        .child(panel(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(section_title("Memory insights"))
                .child(dynamic(move || {
                    let Some(s) = insights.get().flatten() else {
                        return empty_state("No snapshot yet", "Waiting for the daemon snapshot or local event log.")
                            .into_element();
                    };
                    let mut cards: Vec<AnyElement> = Vec::new();
                    for event in s.events.iter().rev() {
                        if event_kind(event) != "memory_insight" {
                            continue;
                        }
                        let payload = event_payload(event);
                        let generated = payload
                            .get("generated_at")
                            .and_then(Value::as_str)
                            .unwrap_or_else(|| event_time(event));
                        let run_count = payload.get("run_count").and_then(Value::as_u64).unwrap_or(0);
                        let summary_count = payload.get("summary_count").and_then(Value::as_u64).unwrap_or(0);
                        let patterns = payload
                            .get("patterns")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let mut pattern_rows: Vec<AnyElement> = Vec::new();
                        for pattern in patterns.iter().take(6) {
                            let title = pattern
                                .get("title")
                                .and_then(Value::as_str)
                                .or_else(|| pattern.get("pattern").and_then(Value::as_str))
                                .unwrap_or("Pattern")
                                .to_string();
                            let confidence = pattern.get("confidence").and_then(Value::as_f64).unwrap_or(0.0) * 100.0;
                            let observed = pattern.get("observed_count").and_then(Value::as_u64).unwrap_or(0);
                            let suggestion = pattern
                                .get("suggestion")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            pattern_rows.push(
                                subtle_panel(
                                    view()
                                        .flex_col()
                                        .gap(px(4.0))
                                        .child(
                                            view()
                                                .flex_row()
                                                .gap(px(6.0))
                                                .items_center()
                                                .flex_wrap()
                                                .child(tag(title, Tone::Accent))
                                                .child(chip(format!("{confidence:.0}% confidence")))
                                                .child(chip(format!("{observed} observations"))),
                                        )
                                        .child(
                                            text(suggestion)
                                                .text_size(px(12.0))
                                                .text_color(move || theme().foreground),
                                        ),
                                )
                                .into_element(),
                            );
                        }
                        if pattern_rows.is_empty() {
                            pattern_rows.push(muted(move || "No patterns exceeded the configured threshold.".into()).into_element());
                        }
                        cards.push(
                            subtle_panel(
                                view()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        view()
                                            .flex_row()
                                            .gap(px(6.0))
                                            .items_center()
                                            .flex_wrap()
                                            .child(tag("Advisory", Tone::Warning))
                                            .child(chip(format!("Recorded {}", local_time(generated))))
                                            .child(chip(format!("{run_count} runs")))
                                            .child(chip(format!("{summary_count} summaries"))),
                                    )
                                    .children(pattern_rows),
                            )
                            .into_element(),
                        );
                        if cards.len() >= 5 {
                            break;
                        }
                    }
                    if cards.is_empty() {
                        return empty_state(
                            "No memory insights yet",
                            "Enable memory patterns and keep summaries running to surface habits such as long sessions or frequent switching.",
                        )
                        .into_element();
                    }
                    view().flex_col().gap(px(8.0)).children(cards).into_element()
                })),
        ))
        .child(panel(
            view()
                .flex_col()
                .gap(px(8.0))
                .child(section_title("Summary settings"))
                .child(when(move || !draft.get().is_null(), move || {
                    view()
                        .flex_col()
                        .gap(px(8.0))
                        .child(draft_toggle(
                            draft,
                            &["summaries", "hourly_enabled"],
                            "Hourly summaries",
                            Some("Aggregate the hour's observations, OCR and diffs."),
                        ))
                        .child(draft_toggle(
                            draft,
                            &["summaries", "daily_enabled"],
                            "Daily summaries",
                            Some("Aggregate hourly summaries and notable events."),
                        ))
                        .child(draft_toggle(
                            draft,
                            &["summaries", "weekly_enabled"],
                            "Weekly summaries",
                            Some("Aggregate the week's activity and curation outcomes."),
                        ))
                        .child(draft_toggle(
                            draft,
                            &["summaries", "curation_enabled"],
                            "Original-image curation",
                            Some("Summaries can keep or delete curated original images."),
                        ))
                        .child(
                            view()
                                .flex_row()
                                .gap(px(10.0))
                                .flex_wrap()
                                .child(draft_field(draft, &["summaries", "hourly_cron"], "Hourly schedule", Some("5-field cron expression"), false))
                                .child(draft_field(draft, &["summaries", "daily_cron"], "Daily schedule", Some("5-field cron expression"), false))
                                .child(draft_field(draft, &["summaries", "weekly_cron"], "Weekly schedule", Some("5-field cron expression"), false))
                                .child(draft_number_field(draft, &["summaries", "timezone_offset_minutes"], "Timezone offset (minutes)", Some("Local offset used in summary time ranges."), true)),
                        )
                        .child(
                            view()
                                .flex_row()
                                .gap(px(10.0))
                                .flex_wrap()
                                .child(draft_number_field(draft, &["summaries", "max_runs"], "Max runs", None, true))
                                .child(draft_number_field(draft, &["summaries", "max_context_chars"], "Max context chars", None, true)),
                        )
                        .child(draft_toggle(
                            draft,
                            &["summaries", "include_ocr_text"],
                            "Include OCR text",
                            Some("Feed OCR text into summaries."),
                        ))
                        .child(draft_toggle(
                            draft,
                            &["summaries", "include_diff_regions"],
                            "Include diff regions",
                            Some("Include changed-region metadata in summaries."),
                        ))
                        .into_element()
                }))
                .child(primary_button("Save summary settings", move || save.save_config())),
        ))
}

// ---------------------------------------------------------------------------
// Chat
// ---------------------------------------------------------------------------

fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => {
            if *flag {
                "Yes".into()
            } else {
                "No".into()
            }
        }
        Value::Null => "—".into(),
        _ => String::new(),
    }
}

fn human_key(key: &str) -> String {
    let mut label = key.replace('_', " ");
    if let Some(first) = label.chars().next() {
        let upper = first.to_uppercase().to_string();
        label.replace_range(0..first.len_utf8(), &upper);
    }
    label
}

fn structured_value_view(value: &Value, depth: usize) -> AnyElement {
    match value {
        Value::Object(map) => {
            if map.is_empty() {
                return muted(move || "Empty".into()).into_element();
            }
            view()
                .flex_col()
                .gap(px(3.0))
                .children(map.iter().take(24).map(|(key, val)| {
                    let label = human_key(key);
                    match val {
                        Value::Object(_) | Value::Array(_) if depth < 3 => subtle_panel(
                            view()
                                .flex_col()
                                .gap(px(4.0))
                                .child(caption(label))
                                .child(structured_value_view(val, depth + 1)),
                        )
                        .into_element(),
                        Value::Object(inner) => {
                            info_row(label, chip(format!("{} fields", inner.len()))).into_element()
                        }
                        Value::Array(items) => {
                            info_row(label, chip(format!("{} items", items.len()))).into_element()
                        }
                        _ => info_row(
                            label,
                            text(truncate(&scalar_text(val), 500))
                                .text_size(px(11.0))
                                .text_color(move || theme().foreground),
                        )
                        .into_element(),
                    }
                }))
                .into_element()
        }
        Value::Array(items) => {
            if items.is_empty() {
                return muted(move || "Empty list".into()).into_element();
            }
            let all_scalar = items
                .iter()
                .all(|item| !matches!(item, Value::Object(_) | Value::Array(_)));
            if all_scalar {
                return view()
                    .flex_row()
                    .gap(px(4.0))
                    .flex_wrap()
                    .children(
                        items
                            .iter()
                            .take(24)
                            .map(|item| chip(truncate(&scalar_text(item), 60))),
                    )
                    .into_element();
            }
            if depth >= 3 {
                return info_row("Items", chip(format!("{} items", items.len()))).into_element();
            }
            view()
                .flex_col()
                .gap(px(4.0))
                .children(items.iter().take(24).map(|item| {
                    if matches!(item, Value::Object(_) | Value::Array(_)) {
                        subtle_panel(structured_value_view(item, depth + 1)).into_element()
                    } else {
                        text(truncate(&scalar_text(item), 500))
                            .text_size(px(11.0))
                            .text_color(move || theme().foreground)
                            .into_element()
                    }
                }))
                .into_element()
        }
        Value::String(raw) => {
            let trimmed = raw.trim();
            if depth < 3
                && (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
            {
                return structured_value_view(&parsed, depth + 1);
            }
            text(raw.clone())
                .text_size(px(12.0))
                .text_color(move || theme().foreground)
                .into_element()
        }
        other => text(truncate(&scalar_text(other), 500))
            .text_size(px(12.0))
            .text_color(move || theme().foreground)
            .into_element(),
    }
}

fn parsed_arguments(raw: &str) -> Option<Value> {
    serde_json::from_str::<Value>(raw.trim()).ok()
}

fn tool_call_card(call: &crate::backend::chat::ToolCall) -> AnyElement {
    let body = match parsed_arguments(&call.arguments) {
        Some(value) => structured_value_view(&value, 0),
        None => text(truncate(call.arguments.trim(), 400))
            .text_size(px(11.0))
            .text_color(move || theme().muted_foreground)
            .into_element(),
    };
    subtle_panel(
        view()
            .flex_col()
            .gap(px(6.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .flex_wrap()
                    .child(tag("Tool call", Tone::Accent))
                    .child(
                        text(call.name.clone())
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().foreground),
                    ),
            )
            .child(body),
    )
    .into_element()
}

fn tool_result_card(message: &crate::backend::chat::ChatMessage) -> AnyElement {
    let name = message.tool_name.clone().unwrap_or_else(|| "tool".into());
    let lower = message.content.to_lowercase();
    let is_error = lower.starts_with("tool error")
        || lower.starts_with("mcp error")
        || lower.starts_with("tool task");
    let body = match parsed_arguments(&message.content) {
        Some(value) => structured_value_view(&value, 0),
        None => {
            let readable = llm_text(&Value::String(message.content.clone()));
            text(truncate(&readable, 800))
                .text_size(px(12.0))
                .text_color(move || theme().foreground)
                .into_element()
        }
    };
    subtle_panel(
        view()
            .flex_col()
            .gap(px(6.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .flex_wrap()
                    .child(tag(
                        if is_error {
                            "Tool result · error"
                        } else {
                            "Tool result"
                        },
                        if is_error {
                            Tone::Danger
                        } else {
                            Tone::Success
                        },
                    ))
                    .child(chip(name)),
            )
            .child(body),
    )
    .into_element()
}

fn chat_bubble(message: crate::backend::chat::ChatMessage) -> AnyElement {
    let is_user = message.role == "user";
    let is_tool = message.role == "tool";
    let calls = message.tool_calls.clone().unwrap_or_default();
    let mut content: Vec<AnyElement> = Vec::new();
    if !message.content.is_empty() {
        content.push(
            text(message.content.clone())
                .text_size(px(12.0))
                .text_color(move || theme().foreground)
                .into_element(),
        );
    }
    if let Some(calls) = message.tool_calls.as_ref() {
        for call in calls {
            content.push(tool_call_card(call));
        }
    }
    if content.is_empty() && !is_user && !is_tool {
        content.push(muted(move || "(no text)".into()).into_element());
    }
    let (role_label, tone) = if is_user {
        ("You", Tone::Accent)
    } else if is_tool {
        ("Tool", Tone::Neutral)
    } else if !calls.is_empty() {
        ("Assistant · tool calls", Tone::Success)
    } else {
        ("Assistant", Tone::Neutral)
    };
    let bg = if is_user {
        Tone::Accent.surface()
    } else {
        theme().card
    };
    if is_tool {
        return tool_result_card(&message);
    }
    view()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .max_w(px(760.0))
        .rounded(move || theme().radius)
        .bg(move || bg)
        .border(px(1.0))
        .border_color(move || theme().border)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(tag(role_label, tone)),
        )
        .children(content)
        .into_element()
}

pub fn chat(state: AppState) -> impl IntoElement {
    let messages = state.chat_messages;
    let input = state.chat_input;
    let busy = state.chat_busy;
    let error = state.chat_error;
    let send = state.clone();
    let clear = state.clone();
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Chat",
            "Ask the configured LLM about local context. Tool calls (notes, vector search, HTTPS MCP tools) are shown as structured cards.",
        ))
        .child(panel(
            view()
                .flex_col()
                .gap(px(10.0))
                .child(section_title("Conversation"))
                .child(
                    scroll().max_h(px(460.0)).child(dynamic(move || {
                        let list = messages.get();
                        if list.is_empty() {
                            return empty_state(
                                "No messages yet",
                                "Ask about your recent screen memory or notes to start a conversation.",
                            )
                            .into_element();
                        }
                        view()
                            .flex_col()
                            .gap(px(8.0))
                            .children(list.into_iter().map(chat_bubble))
                            .into_element()
                    })),
                )
                .child(
                    text(move || error.get().unwrap_or_default())
                        .text_size(px(12.0))
                        .text_color(move || theme().destructive),
                )
                .child(field(input, true).min_h(px(84.0)).placeholder("Ask about your screen memory"))
                .child(
                    view()
                        .flex_row()
                        .gap(px(8.0))
                        .items_center()
                        .child(primary_button("Send", move || send.send_chat()))
                        .child(secondary_button("Clear", move || clear.clear_chat()))
                        .child(muted(move || {
                            if busy.get() {
                                "Waiting for the model…".into()
                            } else {
                                String::new()
                            }
                        })),
                ),
        ))
}

// ---------------------------------------------------------------------------
// Notes
// ---------------------------------------------------------------------------

pub fn notes(state: AppState) -> impl IntoElement {
    let notes = state.notes;
    let title = state.note_title;
    let content = state.note_content;
    let status = state.save_status;
    let save = state.clone();
    let new_note = state.clone();
    let delete = state.clone();
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Notes",
            "Notes are stored locally in the HyprRecal data directory and versioned on every save.",
        ))
        .child(status_banner(status))
        .child(
            view()
                .flex_row()
                .gap(px(16.0))
                .items_start()
                .child(
                    panel(
                        view()
                            .flex_col()
                            .gap(px(8.0))
                            .min_w(px(280.0))
                            .max_w(px(360.0))
                            .child(section_title("Notes"))
                            .child(primary_button("New note", move || new_note.new_note()))
                            .child(scroll().max_h(px(420.0)).child(dynamic(move || {
                                let list = notes.get().unwrap_or_default();
                                if list.is_empty() {
                                    return empty_state(
                                        "No notes yet",
                                        "Create a note to keep project context for the copilot to read.",
                                    )
                                    .into_element();
                                }
                                view()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .children(list.into_iter().take(100).map(|note| {
                                        let click = state.clone();
                                        let target = note.clone();
                                        let version = format!("v{}", note.version);
                                        let updated = local_time(&note.updated_at);
                                        view()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .p(px(10.0))
                                            .rounded(move || theme().radius)
                                            .bg(move || theme().muted.opacity(0.45))
                                            .border(px(1.0))
                                            .border_color(move || theme().border)
                                            .hover(move |s| s.bg(theme().accent.opacity(0.5)))
                                            .on_press(move || click.edit_note(&target))
                                            .child(
                                                text(note.title.clone())
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(move || theme().foreground),
                                            )
                                            .child(
                                                view()
                                                    .flex_row()
                                                    .gap(px(5.0))
                                                    .items_center()
                                                    .child(chip(updated))
                                                    .child(chip(version)),
                                            )
                                            .into_element()
                                    }))
                                    .into_element()
                            }))),
                    ),
                )
                .child(
                    panel(
                        view()
                            .flex_col()
                            .gap(px(10.0))
                            .flex_1()
                            .child(section_title("Editor"))
                            .child(form_field("Title", None, field(title, false).placeholder("Note title")))
                            .child(form_field(
                                "Content",
                                Some("Notes are local and versioned; the copilot's read_note tool reads them."),
                                field(content, true).min_h(px(260.0)),
                            ))
                            .child(
                                view()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .child(primary_button("Save note", move || save.save_note()))
                                    .child(danger_button("Delete", move || delete.delete_note())),
                            ),
                    ),
                ),
        )
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

fn status_chips(draft: Signal<Value>) -> AnyElement {
    let entries: &[(&str, &str, &[&str], bool)] = &[
        ("OCR", "ocr", &["ocr", "enabled"], true),
        ("Embeddings", "embeddings", &["embeddings", "enabled"], true),
        ("Vector store", "vector", &["vector_store", "enabled"], true),
        ("Database", "db", &["database", "uri"], false),
        ("MCP", "mcp", &["mcp", "enabled"], true),
        ("Chat", "chat", &["chat", "enabled"], true),
    ];
    view()
        .flex_row()
        .gap(px(8.0))
        .flex_wrap()
        .items_center()
        .children(entries.iter().map(|(label, _id, path, is_bool)| {
            let label = label.to_string();
            let path = *path;
            let is_bool = *is_bool;
            let label_on = label.clone();
            let label_off = label.clone();
            tag_dyn(
                move || {
                    let on = if is_bool {
                        json_bool(&draft.get(), path)
                    } else {
                        let uri = json_str(&draft.get(), path);
                        !uri.is_empty() && uri != "[redacted]"
                    };
                    format!(
                        "{} {}",
                        if on {
                            label_on.as_str()
                        } else {
                            label_off.as_str()
                        },
                        if on { "enabled" } else { "off" }
                    )
                },
                move || {
                    let on = if is_bool {
                        json_bool(&draft.get(), path)
                    } else {
                        let uri = json_str(&draft.get(), path);
                        !uri.is_empty() && uri != "[redacted]"
                    };
                    if on { Tone::Success } else { Tone::Neutral }
                },
            )
        }))
        .into_element()
}

fn settings_sections(draft: Signal<Value>) -> AnyElement {
    let capture = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Capture settings"))
            .child(draft_segmented(
                draft,
                &["capture", "mode"],
                "Capture mode",
                Some("interval captures on a fixed timer; smart also reacts to Hyprland focus events."),
                CAPTURE_MODE_OPTIONS,
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_number_field(
                        draft,
                        &["capture", "interval_secs"],
                        "Capture interval (s)",
                        Some("Seconds between screenshots (default 90)."),
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["capture", "smart_min_interval_secs"],
                        "Smart minimum interval (s)",
                        Some("Minimum gap between event-triggered captures."),
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["capture", "smart_max_interval_secs"],
                        "Smart maximum interval (s)",
                        Some("Heartbeat capture interval in smart mode."),
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["capture", "timeout_ms"],
                        "Capture timeout (ms)",
                        Some("How long to wait for the screenshot backend."),
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["capture", "idle_debounce_secs"],
                        "Idle debounce (s)",
                        Some("Minimum delay after an idle frame."),
                        true,
                    )),
            )
            .child(draft_field(
                draft,
                &["capture", "screenshot_command"],
                "Screenshot command",
                Some("e.g. grim -t png -"),
                false,
            ))
            .child(draft_toggle(
                draft,
                &["capture", "enforce_skip_list"],
                "Enforce skip list",
                Some("Evaluate privacy and skip rules before capture."),
            ))
            .child(draft_toggle(
                draft,
                &["capture", "capture_focused_window"],
                "Capture focused window",
                Some("Attempt focused-window geometry when supported."),
            )),
    );

    let privacy = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Privacy & retention"))
            .child(draft_segmented(
                draft,
                &["privacy", "retention_mode"],
                "Retention mode",
                Some("What is kept locally for each capture."),
                RETENTION_OPTIONS,
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_number_field(
                        draft,
                        &["privacy", "retention_days"],
                        "Retention days",
                        Some("Retention window for stored events and originals."),
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["privacy", "crop_ttl_hours"],
                        "Crop TTL (hours)",
                        Some("Deleted after this many hours (default 3)."),
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["privacy", "max_cropped_regions"],
                        "Max cropped regions",
                        Some("Upper bound per frame."),
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["privacy", "max_cropped_bytes"],
                        "Max cropped bytes",
                        Some("Upper bound per frame payload."),
                        true,
                    )),
            )
            .child(draft_toggle(
                draft,
                &["privacy", "require_focus"],
                "Require focus",
                Some("Fail closed when the focused window cannot be determined."),
            ))
            .child(draft_toggle(
                draft,
                &["privacy", "use_builtin_skip_rules"],
                "Use built-in skip rules",
                Some("Skip video players, games, password managers and private windows."),
            ))
            .child(draft_toggle(
                draft,
                &["privacy", "skip_fullscreen"],
                "Skip fullscreen windows",
                Some("Do not capture fullscreen apps."),
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_list_field(
                        draft,
                        &["privacy", "skip_title_patterns"],
                        "Skip title patterns",
                        Some("Comma-separated regexes."),
                    ))
                    .child(draft_list_field(
                        draft,
                        &["privacy", "skip_class_patterns"],
                        "Skip class patterns",
                        Some("Comma-separated regexes."),
                    )),
            ),
    );

    let ocr = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("OCR"))
            .child(draft_toggle(
                draft,
                &["ocr", "enabled"],
                "OCR enabled",
                Some("Run OCR on cropped changed regions."),
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_field(
                        draft,
                        &["ocr", "endpoint"],
                        "OCR endpoint",
                        Some("Only cropped diff images are sent."),
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["ocr", "api_key_env"],
                        "API key environment variable",
                        Some("Name of the env var holding the key."),
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["ocr", "model"],
                        "OCR model",
                        None,
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["ocr", "language"],
                        "Language",
                        Some("e.g. eng"),
                        false,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["ocr", "timeout_ms"],
                        "Timeout (ms)",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["ocr", "max_retries"],
                        "Max retries",
                        None,
                        true,
                    )),
            ),
    );

    let embeddings = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Embeddings"))
            .child(draft_toggle(
                draft,
                &["embeddings", "enabled"],
                "Embeddings enabled",
                Some("Embed OCR text plus structured context."),
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_field(
                        draft,
                        &["embeddings", "endpoint"],
                        "Embedding endpoint",
                        None,
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["embeddings", "api_key_env"],
                        "API key environment variable",
                        None,
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["embeddings", "model"],
                        "Embedding model",
                        None,
                        false,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["embeddings", "dimensions"],
                        "Dimensions",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["embeddings", "timeout_ms"],
                        "Timeout (ms)",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["embeddings", "max_retries"],
                        "Max retries",
                        None,
                        true,
                    )),
            ),
    );

    let vector = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Vector store"))
            .child(draft_toggle(
                draft,
                &["vector_store", "enabled"],
                "Vector store enabled",
                Some("Upsert embeddings with metadata filters."),
            ))
            .child(draft_segmented(
                draft,
                &["vector_store", "adapter"],
                "Adapter",
                Some("Vector-store protocol used for upserts and queries."),
                KIND_ADAPTER,
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_field(
                        draft,
                        &["vector_store", "endpoint"],
                        "Vector store endpoint",
                        None,
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["vector_store", "api_key_env"],
                        "API key environment variable",
                        None,
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["vector_store", "collection"],
                        "Collection",
                        None,
                        false,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["vector_store", "timeout_ms"],
                        "Timeout (ms)",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["vector_store", "max_retries"],
                        "Max retries",
                        None,
                        true,
                    )),
            ),
    );

    let database = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Database"))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_field(draft, &["database", "uri"], "PostgreSQL URI", Some("[redacted] keeps the stored secret; use an env override for production."), false))
                    .child(draft_field(draft, &["database", "uri_env"], "URI environment variable", Some("Env var taking precedence over the stored URI."), false))
                    .child(draft_field(draft, &["database", "schema"], "Schema", None, false))
                    .child(draft_number_field(draft, &["database", "pool_size"], "Pool size", None, true))
                    .child(draft_number_field(draft, &["database", "connect_timeout_ms"], "Connect timeout (ms)", None, true)),
            ),
    );

    let llm = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("LLM"))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_field(
                        draft,
                        &["llm", "endpoint"],
                        "LLM endpoint",
                        Some("OpenAI-compatible chat completions endpoint."),
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["llm", "api_key_env"],
                        "API key environment variable",
                        None,
                        false,
                    ))
                    .child(draft_field(draft, &["llm", "model"], "Model", None, false))
                    .child(draft_number_field(
                        draft,
                        &["llm", "timeout_ms"],
                        "Timeout (ms)",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["llm", "max_retries"],
                        "Max retries",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["llm", "max_tokens"],
                        "Max tokens",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["llm", "temperature"],
                        "Temperature",
                        None,
                        false,
                    )),
            ),
    );

    let project_tracking = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Project tracking"))
            .child(project_tracking_controls(draft)),
    );

    let summaries = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Summaries"))
            .child(draft_toggle(
                draft,
                &["summaries", "hourly_enabled"],
                "Hourly summaries",
                Some("Aggregate the hour's observations."),
            ))
            .child(draft_toggle(
                draft,
                &["summaries", "daily_enabled"],
                "Daily summaries",
                Some("Aggregate hourly summaries."),
            ))
            .child(draft_toggle(
                draft,
                &["summaries", "weekly_enabled"],
                "Weekly summaries",
                Some("Aggregate the week's activity and curation outcomes."),
            ))
            .child(draft_toggle(
                draft,
                &["summaries", "curation_enabled"],
                "Original-image curation",
                Some("Let summaries decide which curated originals to keep or delete."),
            ))
            .child(draft_toggle(
                draft,
                &["summaries", "include_ocr_text"],
                "Include OCR text",
                Some("Feed OCR text into summary prompts."),
            ))
            .child(draft_toggle(
                draft,
                &["summaries", "include_diff_regions"],
                "Include diff regions",
                Some("Include changed-region metadata."),
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_field(
                        draft,
                        &["summaries", "hourly_cron"],
                        "Hourly schedule",
                        None,
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["summaries", "daily_cron"],
                        "Daily schedule",
                        None,
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["summaries", "weekly_cron"],
                        "Weekly schedule",
                        None,
                        false,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["summaries", "timezone_offset_minutes"],
                        "Timezone offset (min)",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["summaries", "max_runs"],
                        "Max runs",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["summaries", "max_context_chars"],
                        "Max context chars",
                        None,
                        true,
                    )),
            ),
    );

    let descriptions = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Capture descriptions"))
            .child(draft_toggle(
                draft,
                &["capture_descriptions", "enabled"],
                "AI capture descriptions",
                Some("Caption recent capture runs in batches."),
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_number_field(
                        draft,
                        &["capture_descriptions", "interval_secs"],
                        "Batch interval (s)",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["capture_descriptions", "batch_size"],
                        "Batch size",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["capture_descriptions", "lookback_hours"],
                        "Lookback (h)",
                        None,
                        true,
                    )),
            ),
    );

    let chat_config = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Chat"))
            .child(draft_toggle(
                draft,
                &["chat", "enabled"],
                "Chat enabled",
                Some("Allow the copilot page to call the LLM."),
            ))
            .child(draft_toggle(
                draft,
                &["chat", "cite_evidence"],
                "Cite evidence",
                Some("Include timestamped evidence references in answers."),
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_number_field(
                        draft,
                        &["chat", "top_k"],
                        "Vector top-k",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["chat", "max_context_chars"],
                        "Max context chars",
                        None,
                        true,
                    ))
                    .child(draft_list_field(
                        draft,
                        &["chat", "allowed_tools"],
                        "Allowed tools",
                        Some("Comma-separated exact tool names or prefix wildcards like read_* or mcp__* (bare * is not allowed)."),
                    )),
            ),
    );

    let mcp = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("MCP servers"))
            .child(draft_toggle(
                draft,
                &["mcp", "enabled"],
                "MCP enabled",
                Some("Allow calling explicitly enabled HTTPS MCP servers."),
            ))
            .child(draft_toggle(
                draft,
                &["mcp", "allow_https_only"],
                "HTTPS only",
                Some("Reject non-HTTPS MCP server URLs."),
            ))
            .child(draft_number_field(
                draft,
                &["mcp", "timeout_ms"],
                "MCP timeout (ms)",
                None,
                true,
            ))
            .child(dynamic(move || {
                let servers = json_get(&draft.get(), &["mcp", "servers"])
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if servers.is_empty() {
                    return empty_state(
                        "No MCP servers configured",
                        "Add HTTPS servers in config.json; tools appear in chat when enabled.",
                    )
                    .into_element();
                }
                view()
                    .flex_col()
                    .gap(px(6.0))
                    .children(servers.iter().take(30).map(|server| {
                        let name = server
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("Unnamed server")
                            .to_string();
                        let url = server
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let env = server
                            .get("api_key_env")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let enabled = server
                            .get("enabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let mut chips: Vec<AnyElement> = vec![chip(url)];
                        if !env.is_empty() {
                            chips.push(chip(format!("Key env {env}")));
                        }
                        subtle_panel(
                            view()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    view()
                                        .flex_row()
                                        .gap(px(6.0))
                                        .items_center()
                                        .child(tag(
                                            if enabled { "Enabled" } else { "Disabled" },
                                            if enabled {
                                                Tone::Success
                                            } else {
                                                Tone::Neutral
                                            },
                                        ))
                                        .child(
                                            text(name)
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(move || theme().foreground),
                                        ),
                                )
                                .child(view().flex_row().gap(px(5.0)).flex_wrap().children(chips)),
                        )
                    }))
                    .into_element()
            })),
    );

    let memory = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Memory patterns"))
            .child(draft_toggle(
                draft,
                &["memory", "enabled"],
                "Memory insights enabled",
                Some("Emit advisory patterns from captures and summaries. Never edits config or projects."),
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_number_field(
                        draft,
                        &["memory", "interval_secs"],
                        "Analysis interval (s)",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["memory", "lookback_days"],
                        "Lookback days",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["memory", "min_runs"],
                        "Minimum runs",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["memory", "min_confidence"],
                        "Minimum confidence",
                        Some("Between 0 and 1."),
                        false,
                    )),
            ),
    );

    let web_search = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Web search"))
            .child(draft_toggle(
                draft,
                &["web_search", "enabled"],
                "Web search enabled",
                Some("Allow the chat tool to send sanitized queries to one provider."),
            ))
            .child(draft_segmented(
                draft,
                &["web_search", "provider"],
                "Provider",
                Some("Brave and Tavily use their public APIs; Custom posts JSON to your endpoint."),
                WEB_SEARCH_PROVIDERS,
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_field(
                        draft,
                        &["web_search", "endpoint"],
                        "Search endpoint",
                        Some("Empty uses the provider default; required for custom."),
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["web_search", "api_key_env"],
                        "API key environment variable",
                        None,
                        false,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["web_search", "timeout_ms"],
                        "Timeout (ms)",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["web_search", "max_results"],
                        "Max results (1–10)",
                        None,
                        true,
                    )),
            ),
    );

    let gui = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Desktop settings"))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_field(
                        draft,
                        &["gui_settings", "theme"],
                        "Theme",
                        Some("system, light or dark"),
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["gui_settings", "accent"],
                        "Accent",
                        None,
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["gui_settings", "language"],
                        "Language",
                        None,
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["gui_settings", "default_workspace_filter"],
                        "Default workspace filter",
                        None,
                        false,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["gui_settings", "timeline_days"],
                        "Timeline days",
                        None,
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["gui_settings", "dashboard_refresh_secs"],
                        "Dashboard refresh (s)",
                        None,
                        true,
                    )),
            )
            .child(draft_toggle(
                draft,
                &["gui_settings", "notifications"],
                "Notifications",
                Some("Show capture and summary notifications."),
            ))
            .child(draft_toggle(
                draft,
                &["gui_settings", "compact_timeline"],
                "Compact timeline",
                Some("Use denser rows in the timeline."),
            ))
            .child(draft_toggle(
                draft,
                &["gui_settings", "chart_animations"],
                "Chart animations",
                Some("Animate dashboard charts."),
            ))
            .child(draft_toggle(
                draft,
                &["gui_settings", "start_on_login"],
                "Start on login",
                Some("Launch HyprRecal when the session starts."),
            ))
            .child(draft_toggle(
                draft,
                &["gui_settings", "show_tray_icon"],
                "Show tray icon",
                None,
            ))
            .child(draft_toggle(
                draft,
                &["gui_settings", "minimize_to_tray"],
                "Minimize to tray",
                None,
            ))
            .child(
                view()
                    .flex_col()
                    .gap(px(4.0))
                    .child(caption("Capture interval quick presets (seconds)"))
                    .child(dynamic(move || {
                        let presets = json_get(
                            &draft.get(),
                            &["gui_settings", "capture_interval_quick_presets"],
                        )
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                        if presets.is_empty() {
                            return muted(move || "No quick presets configured.".into())
                                .into_element();
                        }
                        view()
                            .flex_row()
                            .gap(px(5.0))
                            .flex_wrap()
                            .children(
                                presets
                                    .iter()
                                    .filter_map(|n| n.as_u64())
                                    .map(|n| chip(format!("{n}s"))),
                            )
                            .into_element()
                    })),
            ),
    );

    let diff = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Change detection"))
            .child(draft_segmented(
                draft,
                &["diff", "algorithm"],
                "Diff algorithm",
                Some("How consecutive frames are compared."),
                &[("absdiff", "Absolute diff"), ("xor", "XOR")],
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_number_field(
                        draft,
                        &["diff", "pixel_threshold"],
                        "Pixel threshold (0–255)",
                        Some("Per-pixel difference below which a pixel is unchanged."),
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["diff", "min_component_pixels"],
                        "Min component pixels",
                        Some("Ignore speckles smaller than this."),
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["diff", "region_padding"],
                        "Region padding (px)",
                        Some("Expand changed regions by this many pixels."),
                        true,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["diff", "idle_changed_ratio"],
                        "Idle threshold (ratio)",
                        Some("Changed-pixel ratio below which the frame is idle."),
                        false,
                    )),
            )
            .child(draft_toggle(
                draft,
                &["diff", "grayscale"],
                "Compare in grayscale",
                Some("Normalize frames to grayscale before diffing."),
            )),
    );

    let daemon = panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Daemon & diagnostics"))
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_field(
                        draft,
                        &["daemon", "log_level"],
                        "Log level",
                        Some("error, warn, info, debug or trace"),
                        false,
                    ))
                    .child(draft_number_field(
                        draft,
                        &["daemon", "shutdown_timeout_ms"],
                        "Shutdown timeout (ms)",
                        None,
                        true,
                    ))
                    .child(draft_field(
                        draft,
                        &["daemon", "instance"],
                        "Hyprland instance signature",
                        Some("Defaults to HYPRLAND_INSTANCE_SIGNATURE."),
                        false,
                    )),
            )
            .child(
                view()
                    .flex_row()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(draft_field(
                        draft,
                        &["daemon", "db_path"],
                        "Event log path override",
                        Some("Empty uses the data directory's leveldb."),
                        false,
                    ))
                    .child(draft_field(
                        draft,
                        &["daemon", "sock_path"],
                        "IPC socket path override",
                        Some("Empty uses the data directory's ipc.sock."),
                        false,
                    )),
            )
            .child(draft_toggle(
                draft,
                &["daemon", "log_json"],
                "JSON logs",
                Some("Emit structured daemon logs to stdout."),
            )),
    );

    view()
        .flex_col()
        .gap(px(12.0))
        .child(subtle_panel(status_chips(draft)))
        .child(capture)
        .child(privacy)
        .child(diff)
        .child(ocr)
        .child(embeddings)
        .child(vector)
        .child(database)
        .child(llm)
        .child(project_tracking)
        .child(summaries)
        .child(descriptions)
        .child(chat_config)
        .child(mcp)
        .child(web_search)
        .child(memory)
        .child(gui)
        .child(daemon)
        .into_element()
}

pub fn settings(state: AppState) -> impl IntoElement {
    let draft = state.config_draft;
    let status = state.save_status;
    let error = state.config_error;
    let save = state.clone();
    let reload = state.clone();
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Settings",
            "Edit config.json with typed controls. Saving validates the whole config, preserves redacted secrets and signals the daemon to reload.",
        ))
        .child(status_banner(status))
        .child(config_note(error, "Config load issue"))
        .child(
            panel(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .flex_wrap()
                    .child(muted(move || {
                        if draft.get().is_null() {
                            "Loading config.json…".into()
                        } else {
                            "Draft is validated on save; secrets are redacted in this form.".into()
                        }
                    }))
                    .child(
                        view()
                            .flex_row()
                            .gap(px(8.0))
                            .child(primary_button("Save config", move || save.save_config()))
                            .child(secondary_button("Reload", move || reload.reload_config()))
                            .child(secondary_button("Refresh snapshot", {
                                let refresh = state.clone();
                                move || refresh.refresh()
                            })),
                    ),
            ),
        )
        .child(when(move || !draft.get().is_null(), move || {
            settings_sections(draft)
        }))
}

// ---------------------------------------------------------------------------
// Privacy / Data
// ---------------------------------------------------------------------------

fn rule_cards(rules: Value, empty_title: &'static str, empty_hint: &'static str) -> AnyElement {
    let list = rules.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return empty_state(empty_title, empty_hint).into_element();
    }
    view()
        .flex_col()
        .gap(px(6.0))
        .children(list.iter().take(30).map(|rule| {
            let id = rule
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("rule")
                .to_string();
            let reason = rule
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let class_regex = rule
                .get("class_regex")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let title_regex = rule
                .get("title_regex")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let workspace = rule
                .get("workspace")
                .and_then(Value::as_i64)
                .map(|w| format!("Workspace {w}"));
            let phases: Vec<&str> = [
                ("skip_capture", "capture"),
                ("skip_ocr", "OCR"),
                ("skip_embedding", "embedding"),
                ("skip_llm", "LLM"),
            ]
            .into_iter()
            .filter(|(key, _)| rule.get(*key).and_then(Value::as_bool).unwrap_or(false))
            .map(|(_, label)| label)
            .collect();
            let mut chips: Vec<AnyElement> = Vec::new();
            if !class_regex.is_empty() {
                chips.push(chip(format!("Class /{class_regex}/")));
            }
            if !title_regex.is_empty() {
                chips.push(chip(format!("Title /{title_regex}/")));
            }
            if let Some(workspace) = workspace {
                chips.push(chip(workspace));
            }
            for phase in phases {
                chips.push(chip(format!("Skips {phase}")));
            }
            subtle_panel(
                view()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .flex_wrap()
                            .child(tag(format!("Rule {id}"), Tone::Warning))
                            .when(!reason.is_empty(), |v| {
                                v.child(
                                    text(reason)
                                        .text_size(px(12.0))
                                        .text_color(move || theme().foreground),
                                )
                            }),
                    )
                    .child(view().flex_row().gap(px(5.0)).flex_wrap().children(chips)),
            )
        }))
        .into_element()
}

pub fn privacy(state: AppState) -> impl IntoElement {
    let snapshot = state.snapshot;
    let audit = state.snapshot;
    let status = state.save_status;
    let draft = state.config_draft;
    let save_privacy = state.clone();
    let export = state.clone();
    let delete = state.clone();
    let confirm = state.confirm_delete;
    let data_dir = crate::daemon::config::Config::data_dir()
        .display()
        .to_string();
    let config_path = crate::daemon::config::Config::default_path()
        .display()
        .to_string();
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Privacy / Data",
            "Privacy rules, retention mode, local data controls and skip events. Skipped windows are recorded as observations only.",
        ))
        .child(status_banner(status))
        .child(
            panel(
                view()
                    .flex_col()
                    .gap(px(8.0))
                    .child(section_title("Local data"))
                    .child(kv_row("Data directory", move || data_dir.clone()))
                    .child(kv_row("Config file", move || config_path.clone()))
                    .child(
                        view()
                            .flex_row()
                            .gap(px(8.0))
                            .items_center()
                            .flex_wrap()
                            .child(primary_button("Export snapshot", move || export.export_data()))
                            .child(danger_button_dyn(
                                move || {
                                    if confirm.get() {
                                        "Confirm delete log".into()
                                    } else {
                                        "Delete event log".into()
                                    }
                                },
                                move || delete.delete_event_log(),
                            )),
                    )
                    .child(muted(move || {
                        if confirm.get() {
                            "Press Confirm delete log to remove the local event log. Stop the daemon first.".into()
                        } else {
                            "Export writes a redacted snapshot JSON file; deletion is irreversible.".into()
                        }
                    })),
            ),
        )
        .child(
            panel(
                view()
                    .flex_col()
                    .gap(px(8.0))
                    .child(section_title("Privacy settings"))
                    .child(when(move || !draft.get().is_null(), move || {
                        view()
                            .flex_col()
                            .gap(px(8.0))
                            .child(draft_segmented(
                                draft,
                                &["privacy", "retention_mode"],
                                "Retention mode",
                                Some("off, hash_only, cropped_diff, curated or full_frame. Curated keeps originals until a summary deletes them."),
                                RETENTION_OPTIONS,
                            ))
                            .child(draft_toggle(draft, &["privacy", "require_focus"], "Require focus", Some("Fail closed when focus inference is unavailable (recommended).")))
                            .child(draft_toggle(draft, &["privacy", "use_builtin_skip_rules"], "Use built-in skip rules", Some("Video players, games, password managers, incognito windows and fullscreen apps.")))
                            .child(draft_toggle(draft, &["privacy", "skip_fullscreen"], "Skip fullscreen apps", None))
                            .child(
                                view()
                                    .flex_row()
                                    .gap(px(10.0))
                                    .flex_wrap()
                                    .child(draft_number_field(draft, &["privacy", "retention_days"], "Retention days", None, true))
                                    .child(draft_number_field(draft, &["privacy", "crop_ttl_hours"], "Crop TTL (hours)", None, true))
                                    .child(draft_number_field(draft, &["privacy", "max_cropped_regions"], "Max cropped regions", None, true))
                                    .child(draft_number_field(draft, &["privacy", "max_cropped_bytes"], "Max cropped bytes", None, true)),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .gap(px(10.0))
                                    .flex_wrap()
                                    .child(draft_list_field(draft, &["privacy", "skip_title_patterns"], "Skip title patterns", Some("Comma-separated regexes.")))
                                    .child(draft_list_field(draft, &["privacy", "skip_class_patterns"], "Skip class patterns", Some("Comma-separated regexes."))),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .gap(px(6.0))
                                    .flex_wrap()
                                    .child(chip("Built-in: video players"))
                                    .child(chip("Built-in: games & launchers"))
                                    .child(chip("Built-in: password managers"))
                                    .child(chip("Built-in: private browsing"))
                                    .child(chip("Built-in: fullscreen")),
                            )
                            .child(dynamic(move || {
                                view()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(section_title("Extra skip rules"))
                                    .child(rule_cards(
                                        json_get(&draft.get(), &["privacy", "extra_skip_rules"]).clone(),
                                        "No extra skip rules",
                                        "Add rules in config.json to skip specific classes, titles or workspaces.",
                                    ))
                                    .child(section_title("Allow rules"))
                                    .child(rule_cards(
                                        json_get(&draft.get(), &["privacy", "allow_rules"]).clone(),
                                        "No allow rules",
                                        "Allow rules override skip matches for specific classes, titles or workspaces.",
                                    ))
                                    .into_element()
                            }))
                            .into_element()
                    }))
                    .child(when(move || !draft.get().is_null(), move || {
                        let save = save_privacy.clone();
                        primary_button("Save privacy settings", move || save.save_config()).into_element()
                    })),
            ),
        )
        .child(
            panel(
                view()
                    .flex_col()
                    .gap(px(8.0))
                    .child(section_title("Skip audit (recent events)"))
                    .child(dynamic(move || {
                        let Some(s) = audit.get().flatten() else {
                            return empty_state("No snapshot yet", "Waiting for the daemon snapshot or local event log.")
                                .into_element();
                        };
                        let mut skipped = 0usize;
                        let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
                        let mut seen_runs: std::collections::HashSet<String> =
                            std::collections::HashSet::new();
                        for event in &s.events {
                            let kind = event_kind(event);
                            if kind != "capture_skipped" && kind != "focus_observation" {
                                continue;
                            }
                            let payload = event_payload(event);
                            if payload.get("skips").is_some_and(|skips| skips.is_null())
                                || (kind == "focus_observation"
                                    && payload.get("skips").is_none()
                                    && !payload.get("skipped").is_some_and(|v| v.as_bool() == Some(true)))
                            {
                                continue;
                            }
                            let is_skipped = payload
                                .get("skipped")
                                .and_then(Value::as_bool)
                                .unwrap_or(kind == "capture_skipped")
                                || payload
                                    .get("skips")
                                    .and_then(Value::as_array)
                                    .is_some_and(|skips| {
                                        skips
                                            .iter()
                                            .any(|skip| skip.get("skipped").and_then(Value::as_bool) == Some(true))
                                    });
                            if !is_skipped {
                                continue;
                            }
                            // A skipped run logs both a focus observation and a
                            // capture_skipped event; count the run once.
                            if let Some(run_id) =
                                payload.get("run_id").and_then(Value::as_str).filter(|id| !id.is_empty())
                                && !seen_runs.insert(run_id.to_string())
                            {
                                continue;
                            }
                            skipped += 1;
                            let reason = skipped_reason(payload);
                            *reasons.entry(reason).or_default() += 1;
                        }
                        let runtime = snapshot
                            .get()
                            .flatten()
                            .and_then(|s| s.dashboard.get("today")?.get("skipped")?.as_u64())
                            .unwrap_or(skipped as u64);
                        let mut ordered: Vec<(String, usize)> = reasons.into_iter().collect();
                        ordered.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                        let rows: Vec<Vec<AnyElement>> = ordered
                            .iter()
                            .map(|(reason, count)| {
                                let pct = if skipped == 0 {
                                    0.0
                                } else {
                                    *count as f32 / skipped as f32 * 100.0
                                };
                                vec![
                                    tag(truncate(reason, 46), Tone::Warning).into_element(),
                                    text(count.to_string()).text_size(px(12.0)).into_element(),
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(meter(move || pct, Tone::Warning))
                                        .child(text(format!("{pct:.0}%")).text_size(px(11.0)).into_element())
                                        .into_element(),
                                ]
                            })
                            .collect();
                        view()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                view()
                                    .flex_row()
                                    .gap(px(10.0))
                                    .flex_wrap()
                                    .child(stat_tile("Skipped observations", {
                                        let value = skipped.to_string();
                                        move || value.clone()
                                    }, move || "in the current log tail".into()))
                                    .child(stat_tile("Skipped today", move || runtime.to_string(), move || "daemon dashboard tally".into()))
                                    .child(stat_tile("Distinct reasons", {
                                        let value = ordered.len().to_string();
                                        move || value.clone()
                                    }, move || "grouped skip policies".into())),
                            )
                            .child(if ordered.is_empty() {
                                empty_state("No skipped observations", "Skip events appear here when a privacy rule prevents capture.").into_element()
                            } else {
                                table_shell(&["Reason", "Count", "Share"], &[200.0, 60.0, 0.0], rows)
                            })
                            .into_element()
                    })),
            ),
        )
}
