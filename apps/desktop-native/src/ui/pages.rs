//! App pages rendered with NSH native components.
//!
//! No page prints raw event or config JSON: events are projected into badges,
//! tables and prose summaries, and configuration is edited through typed
//! controls bound to the structured config draft.

use std::collections::BTreeMap;

use nsh_base::{SelectItem, button, theme};
use nsh_core::prelude::*;
use serde_json::Value;

use crate::backend::SaveStatus;
use crate::backend::health::HealthLevel;
use crate::backend::models::UiModelStatus;
use crate::backend::providers as backend_providers;
use crate::backend::{AppState, Page};
use crate::daemon::providers::{self as provider_catalog, Category};
use crate::ui::components::{
    TabSpec, Tone, caption, chip, danger_button, danger_button_dyn, danger_button_enabled,
    disclosure, draft_field, draft_list_field, draft_number_field, draft_segmented, draft_toggle,
    empty_state, field, form_field, heading, info_row, json_bool, json_get, json_set, json_str,
    kv_row, meter, muted, panel, primary_button, primary_button_enabled, secondary_button,
    secondary_button_enabled, section_title, select_control, stat_tile, status_banner,
    subtle_panel, table_shell, tabs_bar, tag, tag_dyn, text_field, toggle_row,
};
use crate::ui::events::{
    event_tone, kind as event_kind, kind_label, llm_text, local_time, payload as event_payload,
    project_fields, skipped_reason, summarize_event, summary_text, time as event_time, truncate,
};
use crate::ui::two_column_layout;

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

const PROJECT_TABS: &[TabSpec] = &[
    TabSpec {
        key: "inferred",
        label: "Inferred projects",
    },
    TabSpec {
        key: "rules",
        label: "Tracking rules",
    },
];
const PROJECT_STATUS_TABS: &[TabSpec] = &[
    TabSpec {
        key: "all",
        label: "All",
    },
    TabSpec {
        key: "accepted",
        label: "Accepted",
    },
    TabSpec {
        key: "below",
        label: "Below threshold",
    },
];
const SUMMARY_TABS: &[TabSpec] = &[
    TabSpec {
        key: "list",
        label: "Summary events",
    },
    TabSpec {
        key: "memory",
        label: "Memory insights",
    },
    TabSpec {
        key: "settings",
        label: "Summary schedule",
    },
];
const SUMMARY_PERIOD_TABS: &[TabSpec] = &[
    TabSpec {
        key: "all",
        label: "All periods",
    },
    TabSpec {
        key: "hourly",
        label: "Hourly",
    },
    TabSpec {
        key: "daily",
        label: "Daily",
    },
    TabSpec {
        key: "weekly",
        label: "Weekly",
    },
];
const MEMORY_CONFIDENCE_TABS: &[TabSpec] = &[
    TabSpec {
        key: "all",
        label: "All confidence",
    },
    TabSpec {
        key: "50",
        label: "50%+",
    },
    TabSpec {
        key: "70",
        label: "70%+",
    },
    TabSpec {
        key: "80",
        label: "80%+",
    },
];
const COPILOT_TABS: &[TabSpec] = &[
    TabSpec {
        key: "chat",
        label: "Chat",
    },
    TabSpec {
        key: "notes",
        label: "Notes",
    },
];
const PRIVACY_TABS: &[TabSpec] = &[
    TabSpec {
        key: "rules",
        label: "Privacy & retention",
    },
    TabSpec {
        key: "audit",
        label: "Skip audit",
    },
    TabSpec {
        key: "local-data",
        label: "Local data",
    },
];
const SETTINGS_TABS: &[TabSpec] = &[
    TabSpec {
        key: "capture",
        label: "Capture & diff",
    },
    TabSpec {
        key: "models",
        label: "Models & runtime",
    },
    TabSpec {
        key: "automations",
        label: "Automations",
    },
    TabSpec {
        key: "integrations",
        label: "Integrations",
    },
    TabSpec {
        key: "desktop-daemon",
        label: "Desktop & daemon",
    },
];

/// Start of a local calendar day (`YYYY-MM-DD`) in epoch milliseconds.
fn local_day_start_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let date = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").ok()?;
    let naive = date.and_hms_opt(0, 0, 0)?;
    naive
        .and_local_timezone(chrono::Local)
        .single()
        .map(|at| at.timestamp_millis())
}

/// Exclusive end of a local calendar day (`YYYY-MM-DD`).
fn local_day_end_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let date = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").ok()?;
    let next = date.checked_add_days(chrono::Days::new(1))?;
    let naive = next.and_hms_opt(0, 0, 0)?;
    naive
        .and_local_timezone(chrono::Local)
        .single()
        .map(|at| at.timestamp_millis())
}

fn event_ms(event: &Value) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(event_time(event))
        .ok()
        .map(|at| at.timestamp_millis())
}

fn rfc3339_ms(raw: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.timestamp_millis())
}

fn count_label(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

fn matches_date_range(ms: Option<i64>, from: Option<i64>, to: Option<i64>) -> bool {
    if from.is_none() && to.is_none() {
        return true;
    }
    let Some(ms) = ms else {
        return false;
    };
    from.is_none_or(|start| ms >= start) && to.is_none_or(|end| ms < end)
}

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
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Dashboard",
            "Today's capture activity, current focus, daemon health and recent events.",
        ))
        .child(dashboard_stats(state.snapshot))
        .child(today_glance_panel(
            state.snapshot,
            state.snapshot,
            state.snapshot,
        ))
        .child(current_focus_panel(state.snapshot))
        .child(daemon_health_panel(state.health, state.health))
        .child(recent_events_panel(state.snapshot))
}

type SnapshotResource = Resource<Option<crate::backend::snapshot::UiSnapshot>, String>;
type HealthResource = Resource<Option<crate::backend::health::DaemonHealth>, String>;

fn dashboard_stats(snapshot: SnapshotResource) -> impl IntoElement {
    view()
        .flex_row()
        .gap(px(12.0))
        .flex_wrap()
        .child(stat_tile_hint(
            "Captures today",
            "capture runs recorded",
            snapshot,
            "captures",
        ))
        .child(stat_tile_hint(
            "Changed",
            "meaningful screen diffs",
            snapshot,
            "changed",
        ))
        .child(stat_tile_hint(
            "Idle",
            "frames below diff threshold",
            snapshot,
            "idle",
        ))
        .child(stat_tile_hint(
            "Skipped",
            "privacy/skip rules enforced",
            snapshot,
            "skipped",
        ))
        .child(stat_tile_hint(
            "Errors",
            "daemon or inference errors",
            snapshot,
            "errors",
        ))
}

fn today_glance_panel(
    date: SnapshotResource,
    ratio: SnapshotResource,
    ratio_label: SnapshotResource,
) -> impl IntoElement {
    panel(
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
                                .and_then(|s| s.dashboard.get("today")?.get("idleRatio")?.as_f64())
                                .map(|r| (r * 100.0) as f32)
                                .unwrap_or(0.0)
                        },
                        Tone::Accent,
                    )),
            ),
    )
}

fn current_focus_panel(focus: SnapshotResource) -> impl IntoElement {
    panel(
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
    )
}

fn daemon_health_panel(health: HealthResource, health_list: HealthResource) -> impl IntoElement {
    panel(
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
    )
}

fn recent_events_panel(recent: SnapshotResource) -> impl IntoElement {
    panel(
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
    )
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
    let tabs = state.projects_tab;
    let content_state = state.clone();
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Projects",
            "Inferred projects recorded by the daemon's job pipeline, plus the project-tracking rules and threshold.",
        ))
        .child(status_banner(state.save_status))
        .child(tabs_bar(tabs, "Projects sections", PROJECT_TABS))
        .child(dynamic(move || match tabs.get() {
            "rules" => projects_rules_tab(content_state.clone()),
            _ => projects_inferred_tab(content_state.clone()),
        }))
}

fn projects_rules_tab(state: AppState) -> AnyElement {
    let draft = state.config_draft;
    let save = state;
    panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Project tracking settings"))
            .child(caption(
                "Project tracking settings live only here. Saving validates the whole config.json and signals the daemon to reload.",
            ))
            .child(when(move || !draft.get().is_null(), move || {
                project_tracking_controls(draft)
            }))
            .child(primary_button("Save project settings", move || {
                save.save_config()
            })),
    )
    .into_element()
}

fn filtered_project_events(state: &AppState) -> Vec<Value> {
    let Some(snapshot) = state.snapshot.get().flatten() else {
        return Vec::new();
    };
    let query = state.projects_query.get().trim().to_lowercase();
    let status = state.projects_status.get();
    let mut items = Vec::new();
    for event in snapshot.events.iter().rev() {
        if event_kind(event) != "project_inference" {
            continue;
        }
        let fields = project_fields(event_payload(event));
        if status == "accepted" && !fields.accepted {
            continue;
        }
        if status == "below" && fields.accepted {
            continue;
        }
        if !query.is_empty() {
            let haystack = format!("{} {}", fields.name, fields.reason).to_lowercase();
            if !haystack.contains(&query) {
                continue;
            }
        }
        items.push(event.clone());
    }
    items
}

fn project_card(event: &Value) -> AnyElement {
    let payload = event_payload(event);
    let fields = project_fields(payload);
    let when = event_time(event).to_string();
    let confidence = fields.confidence * 100.0;
    let threshold = fields.threshold * 100.0;
    let tone = if fields.accepted {
        Tone::Success
    } else {
        Tone::Warning
    };
    let accepted_label = if fields.accepted {
        format!("Accepted · threshold {threshold:.0}%")
    } else {
        format!("Below threshold · {threshold:.0}%")
    };
    let reason = if fields.reason.trim().is_empty() {
        "No reason recorded.".into()
    } else {
        fields.reason
    };
    let name = fields.name;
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
    .into_element()
}

fn projects_inferred_tab(state: AppState) -> AnyElement {
    let rows_state = state.clone();
    let load_state = state.clone();
    panel(
        view()
            .flex_col()
            .gap(px(10.0))
            .child(section_title("Inferred projects"))
            .child(text_field(
                state.projects_query,
                "Search inferred projects",
                "Search name or reason",
            ))
            .child(tabs_bar(
                state.projects_status,
                "Inferred project status filter",
                PROJECT_STATUS_TABS,
            ))
            .child(dynamic(move || {
                let Some(_) = rows_state.snapshot.get().flatten() else {
                    return empty_state(
                        "No snapshot yet",
                        "Waiting for the daemon snapshot or local event log.",
                    )
                    .into_element();
                };
                let items = filtered_project_events(&rows_state);
                let total = items.len();
                if total == 0 {
                    return empty_state(
                        "No inferred projects match",
                        "Adjust the search or status filter, or enable project tracking on Tracking rules.",
                    )
                    .into_element();
                }
                let limit = rows_state.projects_limit.get();
                let shown = total.min(limit);
                let list_state = rows_state.clone();
                let list_count = rows_state.clone();
                let virtual_list = list(
                    move || {
                        let total = filtered_project_events(&list_count).len();
                        total.min(list_count.projects_limit.get())
                    },
                    move |at| {
                        let row_state = list_state.clone();
                        dynamic(move || {
                            let index = at.index();
                            let items = filtered_project_events(&row_state);
                            match items.get(index) {
                                Some(event) => view()
                                    .pb(px(8.0))
                                    .child(project_card(event))
                                    .into_element(),
                                None => view().into_element(),
                            }
                        })
                    },
                )
                .h(px(360.0))
                .w_full()
                .min_w(px(0.0));
                let mut body = view()
                    .flex_col()
                    .gap(px(8.0))
                    .child(muted(move || {
                        format!(
                            "Showing {shown} of {total} inferred project{}",
                            if total == 1 { "" } else { "s" }
                        )
                    }))
                    .child(virtual_list);
                if total > shown {
                    body = body.child(secondary_button("Load more projects", move || {
                        load_state.projects_limit.update(|limit| *limit += 20);
                    }));
                }
                body.into_element()
            })),
    )
    .into_element()
}

// ---------------------------------------------------------------------------
// Summaries
// ---------------------------------------------------------------------------

pub fn summaries(state: AppState) -> impl IntoElement {
    let tabs = state.summaries_tab;
    let content_state = state.clone();
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Summaries",
            "Hourly, daily and weekly summaries produced by the scheduled LLM jobs, advisory memory insights, and the summary schedule.",
        ))
        .child(status_banner(state.save_status))
        .child(tabs_bar(tabs, "Summaries sections", SUMMARY_TABS))
        .child(dynamic(move || match tabs.get() {
            "memory" => memory_insights_tab(content_state.clone()),
            "settings" => summary_schedule_tab(content_state.clone()),
            _ => summary_events_tab(content_state.clone()),
        }))
}

fn local_ms_label(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}

fn filtered_summary_events(state: &AppState) -> Vec<Value> {
    let Some(snapshot) = state.snapshot.get().flatten() else {
        return Vec::new();
    };
    let query = state.summaries_query.get().trim().to_lowercase();
    let period = state.summaries_period.get();
    let from = local_day_start_ms(&state.summaries_from.get());
    let to = local_day_end_ms(&state.summaries_to.get());
    let mut items = Vec::new();
    for event in snapshot.events.iter().rev() {
        if event_kind(event) != "summary" {
            continue;
        }
        let payload = event_payload(event);
        let event_period = payload
            .get("period")
            .and_then(Value::as_str)
            .unwrap_or("summary");
        if period != "all" && event_period != period {
            continue;
        }
        let body = summary_text(payload);
        let model = payload.get("model").and_then(Value::as_str).unwrap_or("");
        if !query.is_empty() {
            let haystack = format!("{body} {model}").to_lowercase();
            if !haystack.contains(&query) {
                continue;
            }
        }
        let when_ms = payload
            .get("starts_at")
            .or_else(|| payload.get("startsAt"))
            .and_then(Value::as_str)
            .and_then(rfc3339_ms)
            .or_else(|| event_ms(event));
        if !matches_date_range(when_ms, from, to) {
            continue;
        }
        items.push(event.clone());
    }
    items
}

fn summary_retained_range(state: &AppState) -> Option<(i64, i64)> {
    let snapshot = state.snapshot.get().flatten()?;
    let mut range: Option<(i64, i64)> = None;
    for event in &snapshot.events {
        if event_kind(event) != "summary" {
            continue;
        }
        let Some(ms) = event_ms(event) else {
            continue;
        };
        range = Some(match range {
            Some((min, max)) => (min.min(ms), max.max(ms)),
            None => (ms, ms),
        });
    }
    range
}

fn summary_events_tab(state: AppState) -> AnyElement {
    let rows_state = state.clone();
    let load_state = state.clone();
    panel(
        view()
            .flex_col()
            .gap(px(10.0))
            .child(section_title("Summary events"))
            .child(text_field(
                state.summaries_query,
                "Search summary events",
                "Search summary text or model",
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .flex_wrap()
                    .items_center()
                    .child(tabs_bar(
                        state.summaries_period,
                        "Summary period filter",
                        SUMMARY_PERIOD_TABS,
                    )),
            )
            .child(
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(150.0))
                            .child(text_field(state.summaries_from, "Summaries from date", "YYYY-MM-DD")),
                    )
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(150.0))
                            .child(text_field(state.summaries_to, "Summaries to date", "YYYY-MM-DD")),
                    ),
            )
            .child(dynamic(move || {
                let Some(_) = rows_state.snapshot.get().flatten() else {
                    return empty_state(
                        "No snapshot yet",
                        "Waiting for the daemon snapshot or local event log.",
                    )
                    .into_element();
                };
                let items = filtered_summary_events(&rows_state);
                let total = items.len();
                let range = summary_retained_range(&rows_state);
                let range_note = range.map(|(min, max)| {
                    format!(
                        "Retained summaries cover {} to {}.",
                        local_ms_label(min),
                        local_ms_label(max)
                    )
                });
                if total == 0 {
                    let mut empty = view().flex_col().gap(px(6.0));
                    if let Some(note) = range_note {
                        empty = empty.child(caption(note));
                    }
                    let (title, hint) = if rows_state.snapshot.get().flatten().is_some_and(|s| {
                        s.events.iter().any(|event| event_kind(event) == "summary")
                    }) {
                        (
                            "No summaries match",
                            "Adjust the period, date range or search. Older summaries may have expired under retention.",
                        )
                    } else {
                        (
                            "No summaries yet",
                            "Enable hourly or daily summaries and configure the LLM endpoint.",
                        )
                    };
                    return empty.child(empty_state(title, hint)).into_element();
                }
                let limit = rows_state.summaries_limit.get();
                let shown = total.min(limit);
                let list_state = rows_state.clone();
                let count_state = rows_state.clone();
                let virtual_list = list(
                    move || {
                        filtered_summary_events(&count_state)
                            .len()
                            .min(count_state.summaries_limit.get())
                    },
                    move |at| {
                        let row_state = list_state.clone();
                        dynamic(move || {
                            let index = at.index();
                            let items = filtered_summary_events(&row_state);
                            match items.get(index) {
                                Some(event) => view()
                                    .pb(px(8.0))
                                    .child(summary_card(event))
                                    .into_element(),
                                None => view().into_element(),
                            }
                        })
                    },
                )
                .h(px(400.0))
                .w_full()
                .min_w(px(0.0));
                let mut body = view()
                    .flex_col()
                    .gap(px(8.0))
                    .child(muted(move || {
                        format!(
                            "Showing {shown} of {total} matching summar{}",
                            if total == 1 { "y" } else { "ies" }
                        )
                    }));
                if let Some(note) = range_note {
                    body = body.child(caption(note));
                }
                body = body.child(virtual_list);
                if total > shown {
                    body = body.child(secondary_button("Load more summaries", move || {
                        load_state.summaries_limit.update(|limit| *limit += 10);
                    }));
                }
                body.into_element()
            })),
    )
    .into_element()
}

fn summary_card(event: &Value) -> AnyElement {
    let payload = event_payload(event);
    let period = payload
        .get("period")
        .and_then(Value::as_str)
        .unwrap_or("summary")
        .to_string();
    let tone = if period == "daily" {
        Tone::Success
    } else {
        Tone::Accent
    };
    let body = summary_text(payload);
    let when = event_time(event).to_string();
    let starts_at = payload
        .get("starts_at")
        .or_else(|| payload.get("startsAt"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let ends_at = payload
        .get("ends_at")
        .or_else(|| payload.get("endsAt"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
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
                    .child(tag(period, tone))
                    .children(chips),
            )
            .child(
                text(body)
                    .text_size(px(13.0))
                    .text_color(move || theme().foreground),
            ),
    )
    .into_element()
}

fn memory_pattern_card(pattern: &Value) -> AnyElement {
    let title = pattern
        .get("title")
        .and_then(Value::as_str)
        .or_else(|| pattern.get("pattern").and_then(Value::as_str))
        .unwrap_or("Pattern")
        .to_string();
    let confidence = pattern
        .get("confidence")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        * 100.0;
    let observed = pattern
        .get("observed_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let suggestion = pattern
        .get("suggestion")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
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
    .into_element()
}

fn memory_pattern_text(pattern: &Value, key: &str) -> String {
    pattern
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn memory_pattern_title(pattern: &Value) -> String {
    let title = memory_pattern_text(pattern, "title");
    if title.is_empty() {
        memory_pattern_text(pattern, "pattern")
    } else {
        title
    }
}

fn memory_confidence_threshold(state: &AppState) -> f32 {
    match state.memory_confidence.get() {
        "50" => 0.5,
        "70" => 0.7,
        "80" => 0.8,
        _ => 0.0,
    }
}

fn memory_pattern_matches(pattern: &Value, query: &str, min_confidence: f32) -> bool {
    let confidence = pattern
        .get("confidence")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    if confidence < min_confidence {
        return false;
    }
    if query.is_empty() {
        return true;
    }
    let mut haystack = format!(
        "{} {} {}",
        memory_pattern_title(pattern),
        memory_pattern_text(pattern, "suggestion"),
        memory_pattern_text(pattern, "pattern")
    );
    if let Some(runs) = pattern.get("evidence_run_ids").and_then(Value::as_array) {
        for run in runs.iter().filter_map(Value::as_str) {
            haystack.push(' ');
            haystack.push_str(run);
        }
    }
    haystack.to_lowercase().contains(query)
}

fn filtered_memory_events(state: &AppState) -> Vec<(Value, Vec<Value>)> {
    let Some(snapshot) = state.snapshot.get().flatten() else {
        return Vec::new();
    };
    let query = state.memory_query.get().trim().to_lowercase();
    let min_confidence = memory_confidence_threshold(state);
    let from = local_day_start_ms(&state.memory_from.get());
    let to = local_day_end_ms(&state.memory_to.get());
    let mut items = Vec::new();
    for event in snapshot.events.iter().rev() {
        if event_kind(event) != "memory_insight" {
            continue;
        }
        let payload = event_payload(event);
        let generated = payload
            .get("generated_at")
            .and_then(Value::as_str)
            .unwrap_or("");
        let when_ms = rfc3339_ms(generated).or_else(|| event_ms(event));
        if !matches_date_range(when_ms, from, to) {
            continue;
        }
        let patterns = payload
            .get("patterns")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let kept: Vec<Value> = patterns
            .iter()
            .filter(|pattern| memory_pattern_matches(pattern, &query, min_confidence))
            .cloned()
            .collect();
        if !patterns.is_empty() && kept.is_empty() {
            continue;
        }
        if patterns.is_empty() && (!query.is_empty() || min_confidence > 0.0) {
            continue;
        }
        items.push((event.clone(), kept));
    }
    items
}

fn memory_insight_card(event: &Value, patterns: &[Value]) -> AnyElement {
    let payload = event_payload(event);
    let generated = payload
        .get("generated_at")
        .and_then(Value::as_str)
        .unwrap_or_else(|| event_time(event));
    let run_count = payload
        .get("run_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let summary_count = payload
        .get("summary_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut pattern_rows: Vec<AnyElement> = Vec::new();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for pattern in patterns {
        pattern_rows.push(memory_pattern_card(pattern));
        let title = memory_pattern_title(pattern);
        if let Some(runs) = pattern.get("evidence_run_ids").and_then(Value::as_array) {
            for run in runs.iter().filter_map(Value::as_str) {
                groups
                    .entry(run.to_string())
                    .or_default()
                    .push(title.clone());
            }
        }
    }
    if pattern_rows.is_empty() {
        pattern_rows
            .push(muted(move || "No patterns exceeded the current filter.".into()).into_element());
    }
    let mut card = view()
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
        .children(pattern_rows);
    if !groups.is_empty() {
        card = card.child(caption("Grouped by evidence run")).child(
            view()
                .flex_col()
                .gap(px(4.0))
                .children(groups.into_iter().take(12).map(|(run, titles)| {
                    let label = format!("Run {}", truncate(&run, 20));
                    info_row(
                        label,
                        view()
                            .flex_row()
                            .gap(px(4.0))
                            .flex_wrap()
                            .children(titles.into_iter().take(4).map(chip)),
                    )
                })),
        );
    }
    subtle_panel(card).into_element()
}

fn memory_insights_tab(state: AppState) -> AnyElement {
    let rows_state = state.clone();
    let load_state = state.clone();
    panel(
        view()
            .flex_col()
            .gap(px(10.0))
            .child(section_title("Memory insights"))
            .child(text_field(
                state.memory_query,
                "Search memory insights",
                "Search pattern, suggestion or evidence run",
            ))
            .child(tabs_bar(
                state.memory_confidence,
                "Memory insight confidence filter",
                MEMORY_CONFIDENCE_TABS,
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(150.0))
                            .child(text_field(state.memory_from, "Memory insights from date", "YYYY-MM-DD")),
                    )
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(150.0))
                            .child(text_field(state.memory_to, "Memory insights to date", "YYYY-MM-DD")),
                    ),
            )
            .child(dynamic(move || {
                let Some(_) = rows_state.snapshot.get().flatten() else {
                    return empty_state(
                        "No snapshot yet",
                        "Waiting for the daemon snapshot or local event log.",
                    )
                    .into_element();
                };
                let items = filtered_memory_events(&rows_state);
                let total = items.len();
                if total == 0 {
                    return empty_state(
                        "No memory insights match",
                        "Adjust the confidence, date range or search, or let memory patterns analyze new activity.",
                    )
                    .into_element();
                }
                let limit = rows_state.memory_limit.get();
                let shown = total.min(limit);
                let list_state = rows_state.clone();
                let count_state = rows_state.clone();
                let virtual_list = list(
                    move || {
                        filtered_memory_events(&count_state)
                            .len()
                            .min(count_state.memory_limit.get())
                    },
                    move |at| {
                        let row_state = list_state.clone();
                        dynamic(move || {
                            let index = at.index();
                            let items = filtered_memory_events(&row_state);
                            match items.get(index) {
                                Some((event, patterns)) => view()
                                    .pb(px(8.0))
                                    .child(memory_insight_card(event, patterns))
                                    .into_element(),
                                None => view().into_element(),
                            }
                        })
                    },
                )
                .h(px(420.0))
                .w_full()
                .min_w(px(0.0));
                let mut body = view()
                    .flex_col()
                    .gap(px(8.0))
                    .child(muted(move || {
                        format!(
                            "Showing {shown} of {total} memory insight{}",
                            if total == 1 { "" } else { "s" }
                        )
                    }))
                    .child(virtual_list);
                if total > shown {
                    body = body.child(secondary_button("Load more insights", move || {
                        load_state.memory_limit.update(|limit| *limit += 10);
                    }));
                }
                body.into_element()
            })),
    )
    .into_element()
}

fn summary_schedule_tab(state: AppState) -> AnyElement {
    let draft = state.config_draft;
    let save = state;
    panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Summary settings"))
            .child(caption(
                "Summary schedules and curation live only here. Saving validates the whole config.json.",
            ))
            .child(when(move || !draft.get().is_null(), move || {
                summary_settings_controls(draft)
            }))
            .child(primary_button("Save summary settings", move || {
                save.save_config()
            })),
    )
    .into_element()
}

fn summary_settings_controls(draft: Signal<Value>) -> impl IntoElement {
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
                .child(draft_field(
                    draft,
                    &["summaries", "hourly_cron"],
                    "Hourly schedule",
                    Some("5-field cron expression"),
                    false,
                ))
                .child(draft_field(
                    draft,
                    &["summaries", "daily_cron"],
                    "Daily schedule",
                    Some("5-field cron expression"),
                    false,
                ))
                .child(draft_field(
                    draft,
                    &["summaries", "weekly_cron"],
                    "Weekly schedule",
                    Some("5-field cron expression"),
                    false,
                ))
                .child(draft_number_field(
                    draft,
                    &["summaries", "timezone_offset_minutes"],
                    "Timezone offset (minutes)",
                    Some("Local offset used in summary time ranges."),
                    true,
                )),
        )
        .child(
            view()
                .flex_row()
                .gap(px(10.0))
                .flex_wrap()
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

pub fn copilot(state: AppState) -> impl IntoElement {
    let tabs = state.copilot_tab;
    let content_state = state.clone();
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Copilot",
            "Ask the configured LLM about local context and write local notes the copilot can read and update.",
        ))
        .child(status_banner(state.save_status))
        .child(tabs_bar(tabs, "Copilot sections", COPILOT_TABS))
        .child(dynamic(move || match tabs.get() {
            "notes" => notes_tab(content_state.clone()),
            _ => chat_tab(content_state.clone()),
        }))
}

fn filtered_sessions(state: &AppState) -> Vec<crate::backend::chat::ChatSession> {
    let query = state.chat_session_query.get().trim().to_lowercase();
    let show_archived = state.chat_show_archived.get();
    let mut sessions: Vec<crate::backend::chat::ChatSession> = state
        .chat_sessions
        .get()
        .into_iter()
        .filter(|session| show_archived || !session.archived)
        .filter(|session| {
            if query.is_empty() {
                return true;
            }
            if session.title.to_lowercase().contains(&query) {
                return true;
            }
            session.messages.iter().any(|message| {
                message.content.to_lowercase().contains(&query)
                    || message
                        .tool_name
                        .as_deref()
                        .is_some_and(|name| name.to_lowercase().contains(&query))
                    || message.tool_calls.as_ref().is_some_and(|calls| {
                        calls.iter().any(|call| {
                            call.name.to_lowercase().contains(&query)
                                || call.arguments.to_lowercase().contains(&query)
                        })
                    })
            })
        })
        .collect();
    sessions.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    sessions
}

fn chat_session_row(state: &AppState, session: &crate::backend::chat::ChatSession) -> AnyElement {
    let id = session.id.clone();
    let active = state.active_session_id.get().as_deref() == Some(id.as_str());
    let busy = state.chat_busy;
    let archived = session.archived;
    let confirming = state.chat_confirm_delete.get().as_deref() == Some(id.as_str());
    let title = if session.title.trim().is_empty() {
        "New chat".to_string()
    } else {
        session.title.clone()
    };
    let updated = if session.updated_at.is_empty() {
        "—".to_string()
    } else {
        local_time(&session.updated_at)
    };
    let count = count_label(session.messages.len(), "message", "messages");
    let select_state = state.clone();
    let select_id = id.clone();
    let select_button = button()
        .on_press(move || select_state.select_chat_session(&select_id))
        .disabled(move || busy.get())
        .disabled_style(|style| style.opacity(0.55))
        .selected(move || active)
        .selected_style(|style| {
            style
                .bg(move || theme().muted)
                .border_color(move || theme().primary)
        })
        .w_full()
        .flex_col()
        .items_start()
        .gap(px(3.0))
        .p(px(8.0))
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(px(1.0))
        .border_color(move || theme().border)
        .hover(|style| style.bg(move || theme().muted.opacity(0.65)))
        .focus_visible(|style| style.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            text(title)
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            view()
                .flex_row()
                .gap(px(4.0))
                .flex_wrap()
                .items_center()
                .child(chip(updated))
                .child(chip(count))
                .when(archived, |row| row.child(tag("Archived", Tone::Warning))),
        );
    let archive_state = state.clone();
    let archive_id = id.clone();
    let archive_button = secondary_button_enabled(
        if archived { "Unarchive" } else { "Archive" },
        move || !busy.get(),
        move || archive_state.archive_chat_session(&archive_id),
    );
    let delete_slot = state.chat_confirm_delete;
    let delete_id = id;
    let delete_control = if confirming {
        let delete_state = state.clone();
        view()
            .flex_row()
            .gap(px(4.0))
            .flex_wrap()
            .child(danger_button_enabled(
                "Confirm delete",
                move || !busy.get(),
                move || delete_state.delete_chat_session(&delete_id),
            ))
            .child(secondary_button("Cancel", move || delete_slot.set(None)))
            .into_element()
    } else {
        danger_button_enabled(
            "Delete",
            move || !busy.get(),
            move || delete_slot.set(Some(delete_id.clone())),
        )
        .into_element()
    };
    subtle_panel(
        view().flex_col().gap(px(6.0)).child(select_button).child(
            view()
                .flex_row()
                .gap(px(4.0))
                .flex_wrap()
                .child(archive_button)
                .child(delete_control),
        ),
    )
    .into_element()
}

fn chat_sessions_panel(state: AppState) -> AnyElement {
    let busy = state.chat_busy;
    let new_state = state.clone();
    let show_signal = state.chat_show_archived;
    let rows_state = state.clone();
    let count_state = state.clone();
    panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .w_full()
            .min_w(px(0.0))
            .child(section_title("Conversations"))
            .child(primary_button_enabled(
                "New chat",
                move || !busy.get(),
                move || new_state.new_chat_session(),
            ))
            .child(text_field(
                state.chat_session_query,
                "Search conversations",
                "Search message text",
            ))
            .child(toggle_row(
                "Show archived",
                None,
                move || show_signal.get(),
                move |next| show_signal.set(next),
            ))
            .child(dynamic(move || {
                let sessions = filtered_sessions(&count_state);
                if sessions.is_empty() {
                    if count_state.chat_sessions.get().is_empty() {
                        return empty_state(
                            "No conversations yet",
                            "Send a message in Chat to save a conversation here.",
                        )
                        .into_element();
                    }
                    return empty_state(
                        "No conversations match",
                        "Clear the search or show archived conversations.",
                    )
                    .into_element();
                }
                let total = sessions.len();
                let list_state = rows_state.clone();
                let list_count = rows_state.clone();
                let virtual_list = list(
                    move || filtered_sessions(&list_count).len(),
                    move |at| {
                        let row_state = list_state.clone();
                        dynamic(move || {
                            let index = at.index();
                            let sessions = filtered_sessions(&row_state);
                            match sessions.get(index) {
                                Some(session) => view()
                                    .pb(px(8.0))
                                    .child(chat_session_row(&row_state, session))
                                    .into_element(),
                                None => view().into_element(),
                            }
                        })
                    },
                )
                .h(px(300.0))
                .w_full()
                .min_w(px(0.0));
                view()
                    .flex_col()
                    .gap(px(6.0))
                    .child(muted(move || {
                        count_label(total, "conversation", "conversations")
                    }))
                    .child(virtual_list)
                    .into_element()
            })),
    )
    .into_element()
}

fn conversation_panel(state: AppState) -> AnyElement {
    let messages = state.chat_messages;
    let input = state.chat_input;
    let busy = state.chat_busy;
    let error = state.chat_error;
    let message_limit = state.chat_message_limit;
    let send = state.clone();
    let clear = state.clone();
    let header_state = state;
    panel(
        view()
            .flex_col()
            .gap(px(10.0))
            .flex_1()
            .min_w(px(0.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(section_title("Conversation"))
                    .child(dynamic(move || {
                        let Some(id) = header_state.active_session_id.get() else {
                            return view().into_element();
                        };
                        let session = header_state
                            .chat_sessions
                            .get()
                            .into_iter()
                            .find(|session| session.id == id);
                        match session {
                            Some(session) => view()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .flex_wrap()
                                .child(chip(truncate(
                                    if session.title.trim().is_empty() {
                                        "New chat"
                                    } else {
                                        session.title.as_str()
                                    },
                                    32,
                                )))
                                .when(session.archived, |row| {
                                    row.child(tag("Archived", Tone::Warning))
                                })
                                .into_element(),
                            None => view().into_element(),
                        }
                    })),
            )
            .child(
                scroll()
                    .max_h(px(460.0))
                    .min_w(px(0.0))
                    .child(dynamic(move || {
                        let list = messages.get();
                        if list.is_empty() {
                            return empty_state(
                            "No messages yet",
                            "Ask about your recent screen memory or notes to start a conversation.",
                        )
                        .into_element();
                        }
                        let visible_limit = message_limit.get().max(1);
                        let start = list.len().saturating_sub(visible_limit);
                        let shown = list.len() - start;
                        let total = list.len();
                        let mut body = view().flex_col().gap(px(8.0));
                        if start > 0 {
                            body = body.child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .flex_wrap()
                                    .child(secondary_button("Load older messages", move || {
                                        message_limit.update(|limit| *limit += 30);
                                    }))
                                    .child(muted(move || {
                                        format!("Showing last {shown} of {total} messages")
                                    })),
                            );
                        }
                        body.children(list.into_iter().skip(start).map(chat_bubble))
                            .into_element()
                    })),
            )
            .child(
                text(move || error.get().unwrap_or_default())
                    .text_size(px(12.0))
                    .text_color(move || theme().destructive),
            )
            .child(
                field(input, true)
                    .min_h(px(84.0))
                    .label("Chat message")
                    .placeholder("Ask about your screen memory"),
            )
            .child(
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .items_center()
                    .flex_wrap()
                    .child(primary_button_enabled(
                        "Send",
                        move || !busy.get(),
                        move || send.send_chat(),
                    ))
                    .child(secondary_button_enabled(
                        "Clear",
                        move || !busy.get(),
                        move || clear.clear_chat(),
                    ))
                    .child(muted(move || {
                        if busy.get() {
                            "Waiting for the model…".into()
                        } else {
                            String::new()
                        }
                    })),
            ),
    )
    .into_element()
}

fn chat_tab(state: AppState) -> AnyElement {
    let two_column = two_column_layout();
    let sessions = view()
        .style_with(move |style| {
            if two_column.get() {
                style.w(px(300.0)).flex_shrink_0()
            } else {
                style.w_full()
            }
        })
        .child(chat_sessions_panel(state.clone()));
    let conversation = view()
        .flex_col()
        .flex_1()
        .min_w(px(0.0))
        .w_full()
        .child(conversation_panel(state));
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(12.0))
        .style_with(move |style| {
            if two_column.get() {
                style.flex_row().items_start()
            } else {
                style.flex_col().items_stretch()
            }
        })
        .child(sessions)
        .child(conversation)
        .into_element()
}

// ---------------------------------------------------------------------------
// Notes (Copilot tab)
// ---------------------------------------------------------------------------

fn filtered_notes(state: &AppState) -> Vec<crate::backend::notes::Note> {
    let notes = state.notes.get().unwrap_or_default();
    let query = state.notes_query.get().trim().to_lowercase();
    let project = state.notes_project_filter.get().trim().to_string();
    let from = local_day_start_ms(&state.notes_from.get());
    let show_archived = state.notes_show_archived.get();
    notes
        .into_iter()
        .filter(|note| {
            if !show_archived && note.archived {
                return false;
            }
            if !project.is_empty() && note.project_id.as_deref() != Some(project.as_str()) {
                return false;
            }
            if !query.is_empty() {
                let haystack = format!("{} {}", note.title, note.content).to_lowercase();
                if !haystack.contains(&query) {
                    return false;
                }
            }
            from.is_none() || matches_date_range(rfc3339_ms(&note.updated_at), from, None)
        })
        .collect()
}

fn note_row(state: &AppState, note: &crate::backend::notes::Note) -> AnyElement {
    let click_state = state.clone();
    let target = note.clone();
    let active = state.selected_note_id.get().as_deref() == Some(note.id.as_str());
    let updated = local_time(&note.updated_at);
    let version = format!("v{}", note.version);
    let project = note
        .project_id
        .as_deref()
        .map(|id| format!("Project {}", truncate(id, 18)));
    let archived = note.archived;
    let title = note.title.clone();
    button()
        .on_press(move || click_state.edit_note(&target))
        .selected(move || active)
        .selected_style(|style| {
            style
                .bg(move || theme().muted)
                .border_color(move || theme().primary)
        })
        .w_full()
        .flex_col()
        .items_start()
        .gap(px(3.0))
        .p(px(9.0))
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(px(1.0))
        .border_color(move || theme().border)
        .hover(|style| style.bg(move || theme().muted.opacity(0.55)))
        .focus_visible(|style| style.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            text(title)
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            view()
                .flex_row()
                .gap(px(5.0))
                .flex_wrap()
                .items_center()
                .child(chip(updated))
                .child(chip(version))
                .when(project.is_some(), |row| {
                    row.child(chip(project.unwrap_or_default()))
                })
                .when(archived, |row| row.child(tag("Archived", Tone::Warning))),
        )
        .into_element()
}

fn notes_list_panel(state: AppState) -> AnyElement {
    let new_state = state.clone();
    let show_signal = state.notes_show_archived;
    let rows_state = state.clone();
    let count_state = state.clone();
    panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .w_full()
            .min_w(px(0.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(section_title("Notes"))
                    .child(primary_button("New note", move || new_state.new_note())),
            )
            .child(text_field(
                state.notes_query,
                "Search notes",
                "Search title or content",
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(view().flex_1().min_w(px(120.0)).child(text_field(
                        state.notes_project_filter,
                        "Filter notes by project id",
                        "Project id",
                    )))
                    .child(view().flex_1().min_w(px(140.0)).child(text_field(
                        state.notes_from,
                        "Updated after date",
                        "YYYY-MM-DD",
                    ))),
            )
            .child(toggle_row(
                "Show archived notes",
                None,
                move || show_signal.get(),
                move |next| show_signal.set(next),
            ))
            .child(dynamic(move || {
                let items = filtered_notes(&count_state);
                let total = items.len();
                if total == 0 {
                    let any_notes = count_state
                        .notes
                        .get()
                        .is_some_and(|notes| !notes.is_empty());
                    return empty_state(
                        if any_notes {
                            "No notes match"
                        } else {
                            "No notes yet"
                        },
                        if any_notes {
                            "Adjust the search, project filter, date or archived toggle."
                        } else {
                            "Create a note to keep project context for the copilot to read."
                        },
                    )
                    .into_element();
                }
                let limit = count_state.notes_limit.get();
                let shown = total.min(limit);
                let list_state = rows_state.clone();
                let list_count = rows_state.clone();
                let virtual_list = list(
                    move || {
                        filtered_notes(&list_count)
                            .len()
                            .min(list_count.notes_limit.get())
                    },
                    move |at| {
                        let row_state = list_state.clone();
                        dynamic(move || {
                            let index = at.index();
                            let items = filtered_notes(&row_state);
                            match items.get(index) {
                                Some(note) => view()
                                    .pb(px(6.0))
                                    .child(note_row(&row_state, note))
                                    .into_element(),
                                None => view().into_element(),
                            }
                        })
                    },
                )
                .h(px(380.0))
                .w_full()
                .min_w(px(0.0));
                let load_state = rows_state.clone();
                let mut body = view()
                    .flex_col()
                    .gap(px(8.0))
                    .child(muted(move || {
                        format!(
                            "Showing {shown} of {total} note{}",
                            if total == 1 { "" } else { "s" }
                        )
                    }))
                    .child(virtual_list);
                if total > shown {
                    body = body.child(secondary_button("Load more notes", move || {
                        load_state.notes_limit.update(|limit| *limit += 50);
                    }));
                }
                body.into_element()
            })),
    )
    .into_element()
}

fn notes_editor_panel(state: AppState) -> AnyElement {
    let title = state.note_title;
    let content = state.note_content;
    let selected = state.selected_note_id;
    let notes = state.notes;
    let confirm = state.note_confirm_delete;
    let save = state.clone();
    let archive = state.clone();
    let delete = state.clone();
    let cancel = state;
    panel(
        view()
            .flex_col()
            .gap(px(10.0))
            .flex_1()
            .min_w(px(0.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(section_title("Editor"))
                    .child(dynamic(move || {
                        let archived = selected
                            .get()
                            .and_then(|id| {
                                notes.get().and_then(|list| {
                                    list.into_iter()
                                        .find(|note| note.id == id)
                                        .map(|note| note.archived)
                                })
                            })
                            .unwrap_or(false);
                        if archived {
                            tag("Archived", Tone::Warning).into_element()
                        } else {
                            view().into_element()
                        }
                    })),
            )
            .child(form_field(
                "Title",
                None,
                field(title, false).placeholder("Note title"),
            ))
            .child(form_field(
                "Content",
                Some("Notes are local and versioned; the copilot's read_note tool reads active notes."),
                field(content, true).min_h(px(260.0)),
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .flex_wrap()
                    .items_center()
                    .child(primary_button("Save note", move || save.save_note()))
                    .child(dynamic(move || {
                        let selected_id = selected.get();
                        let note = selected_id.and_then(|id| {
                            notes.get().and_then(|list| {
                                list.into_iter().find(|note| note.id == id)
                            })
                        });
                        match note {
                            Some(note) if note.archived => {
                                let archive = archive.clone();
                                secondary_button("Unarchive", move || {
                                    archive.set_note_archived(false)
                                })
                                .into_element()
                            }
                            Some(_) => {
                                let archive = archive.clone();
                                secondary_button("Archive", move || {
                                    archive.set_note_archived(true)
                                })
                                .into_element()
                            }
                            None => view().into_element(),
                        }
                    }))
                    .child(danger_button_dyn(
                        move || {
                            if confirm.get() {
                                "Confirm delete note".into()
                            } else {
                                "Delete note".into()
                            }
                        },
                        move || delete.delete_note(),
                    ))
                    .child(dynamic(move || {
                        if confirm.get() {
                            let cancel = cancel.clone();
                            secondary_button("Cancel", move || cancel.cancel_delete_note())
                                .into_element()
                        } else {
                            view().into_element()
                        }
                    })),
            ),
    )
    .into_element()
}

fn notes_tab(state: AppState) -> AnyElement {
    let two_column = two_column_layout();
    let list = view()
        .style_with(move |style| {
            if two_column.get() {
                style.w(px(320.0)).flex_shrink_0()
            } else {
                style.w_full()
            }
        })
        .child(notes_list_panel(state.clone()));
    let editor = view()
        .flex_col()
        .flex_1()
        .min_w(px(0.0))
        .w_full()
        .child(notes_editor_panel(state));
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(12.0))
        .style_with(move |style| {
            if two_column.get() {
                style.flex_row().items_start()
            } else {
                style.flex_col().items_stretch()
            }
        })
        .child(list)
        .child(editor)
        .into_element()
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
            let label_off = label;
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

fn capture_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
    ).into_element()
}

/// Format bytes as a short human string (B / MB / GB).
fn format_bytes_short(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.1} GB", value / GB)
    } else if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Model card state tone from the daemon state string.
fn model_state_tone(state: &str) -> Tone {
    match state {
        "installed" => Tone::Success,
        "downloading" => Tone::Warning,
        "failed" => Tone::Danger,
        _ => Tone::Neutral,
    }
}

fn model_state_label(state: &str) -> &'static str {
    match state {
        "installed" => "Installed",
        "downloading" => "Downloading",
        "failed" => "Failed",
        _ => "Not installed",
    }
}

/// The shared ONNX Runtime section. OCR and embedding models live in their
/// own provider sections.
fn runtime_section(state: AppState) -> AnyElement {
    let status = state.save_status;
    let selected = signal(None::<String>);
    panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(section_title("Local runtime"))
                    .child(
                        view().w(px(260.0)).min_w(px(0.0)).child(model_select(
                            state.clone(),
                            "runtime",
                            "Local runtime model",
                            move || selected.get(),
                            move |id| selected.set(Some(id)),
                        )),
                    ),
            )
            .child(status_banner(status))
            .child(caption(
                "ONNX Runtime runs every local OCR and embedding model. Storage is measured from disk. RAM and CPU notes are estimates.",
            ))
            .child(selected_model_card(state, "runtime", move || selected.get())),
    )
    .into_element()
}

/// Local-model card embedded in a provider section. A dropdown picks the
/// model, so one card renders instead of every catalog entry of the kind.
fn local_models_subsection(
    state: AppState,
    draft: Signal<Value>,
    kind: &'static str,
    title: &'static str,
    caption_text: &'static str,
) -> AnyElement {
    let picker_label = if kind == "ocr" {
        "OCR model"
    } else {
        "Embedding model"
    };
    let model_path: &'static [&'static str] = if kind == "ocr" {
        &["ocr", "model_id"]
    } else {
        &["embeddings", "model_id"]
    };
    let default_id = if kind == "ocr" {
        crate::daemon::models::DEFAULT_OCR_MODEL
    } else {
        crate::daemon::models::DEFAULT_EMBEDDING_MODEL
    };
    let selected = move || {
        let id = json_str(&draft.get(), model_path);
        Some(if id.is_empty() {
            default_id.to_string()
        } else {
            id
        })
    };
    let selected_for_card = selected;
    subtle_panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(section_title(title))
                    .child(view().w(px(260.0)).min_w(px(0.0)).child(model_select(
                        state.clone(),
                        kind,
                        picker_label,
                        selected,
                        move |id| json_set(draft, model_path, Value::String(id)),
                    ))),
            )
            .child(caption(caption_text))
            .child(selected_model_card(state, kind, selected_for_card)),
    )
    .into_element()
}

/// Catalog models of `kind` from the current snapshot.
fn catalog_models(state: &AppState, kind: &'static str) -> Vec<UiModelStatus> {
    state
        .snapshot
        .get()
        .flatten()
        .map(|snapshot| snapshot.models)
        .unwrap_or_default()
        .into_iter()
        .filter(|model| model.kind == kind)
        .collect()
}

/// A model dropdown bound to a selected model id.
fn model_select(
    state: AppState,
    kind: &'static str,
    label: &'static str,
    selected: impl Fn() -> Option<String> + Clone + 'static,
    on_select: impl Fn(String) + 'static,
) -> AnyElement {
    let items_state = state.clone();
    let display_state = state;
    let display_selected = selected.clone();
    select_control(
        label,
        move || {
            catalog_models(&items_state, kind)
                .into_iter()
                .map(|model| SelectItem::new(model.id, model.name))
                .collect()
        },
        selected,
        move || {
            let selected_id = display_selected();
            let models = catalog_models(&display_state, kind);
            let chosen = selected_id
                .as_deref()
                .and_then(|id| models.iter().find(|model| model.id == id))
                .or_else(|| models.first());
            chosen.map(|model| model.name.clone()).unwrap_or_default()
        },
        on_select,
    )
    .into_element()
}

/// One card for the selected model of `kind`.
fn selected_model_card(
    state: AppState,
    kind: &'static str,
    selected: impl Fn() -> Option<String> + 'static,
) -> AnyElement {
    let card_state = state;
    dynamic(move || {
        let models = catalog_models(&card_state, kind);
        let selected_id = selected();
        let chosen = selected_id
            .as_deref()
            .and_then(|id| models.iter().find(|model| model.id == id))
            .or_else(|| models.first());
        let Some(model) = chosen else {
            return empty_state(
                "No model status",
                "Start the daemon or refresh the snapshot to load model status.",
            )
            .into_element();
        };
        model_card(&card_state, model)
    })
}

/// One model card: identity, state, resources, and actions.
fn model_card(state: &AppState, model: &UiModelStatus) -> AnyElement {
    let model_id = model.id.clone();
    let name = model.name.clone();
    let kind = model.kind.clone();
    let license = model.license.clone();
    let languages = model.languages.clone();
    let dims = model.dimensions;
    let state_text = model.state.clone();
    let progress = model.progress;
    let error = model.error.clone();
    let ram = model.ram_bytes;
    let threads = model.cpu_threads;
    let gpu = model.gpu_note.clone();
    let intelligence = model.intelligence.clone();
    let disk_estimate = model.disk_bytes;
    let is_runtime = kind == "runtime";
    let kind_label = if is_runtime {
        "Runtime".to_string()
    } else if kind == "ocr" {
        "OCR".to_string()
    } else {
        format!("Embeddings · {dims}d")
    };

    // Measured storage reads live from the snapshot.
    let disk_used = model.disk_used;
    let storage_text = move || {
        if disk_used > 0 {
            format!(
                "{} used (download ~{})",
                format_bytes_short(disk_used),
                format_bytes_short(disk_estimate)
            )
        } else {
            format!("~{} download", format_bytes_short(disk_estimate))
        }
    };

    // Action handlers go through the daemon IPC; refresh keeps cards current.
    fn spawn_model_action(state: &AppState, model_id: String, action: &'static str) {
        let action_app = state.clone();
        let status_app = state.clone();
        let action_id = model_id.clone();
        action_app.spawn_app(async move {
            let result =
                blocking(move || crate::backend::models::send_model_action_cfg(&action_id, action))
                    .await;
            let verb = match action {
                "download" => "Downloading",
                "cancel" => "Cancelled",
                _ => "Deleted",
            };
            let fail_verb = match action {
                "download" => "Download",
                "cancel" => "Cancel",
                _ => "Delete",
            };
            let outcome = match result {
                Ok(Ok(())) => SaveStatus::ok(format!("{verb} {model_id}…")),
                Ok(Err(error)) => SaveStatus::err(format!("{fail_verb} failed: {error}")),
                Err(error) => SaveStatus::err(format!("{fail_verb} task failed: {error}")),
            };
            status_app.set_status(outcome);
            status_app.refresh();
        });
    }
    let model_for_download = model_id.clone();
    let model_for_cancel = model_id.clone();
    let model_for_delete = model_id.clone();
    let download_state = state.clone();
    let cancel_state = state.clone();
    let delete_state = state.clone();
    let download = move || {
        spawn_model_action(&download_state, model_for_download.clone(), "download");
    };
    let cancel = move || {
        spawn_model_action(&cancel_state, model_for_cancel.clone(), "cancel");
    };
    let delete = move || {
        spawn_model_action(&delete_state, model_for_delete.clone(), "delete");
    };

    let downloading = state_text == "downloading";
    let installed = state_text == "installed";
    let failed = state_text == "failed";

    // Buttons: Download when absent, Cancel while downloading, Delete when
    // installed. Typed as boxed closures so the branches share one type.
    type ModelActionFn = Box<dyn Fn() + 'static>;
    let download: ModelActionFn = Box::new(download);
    let cancel: ModelActionFn = Box::new(cancel);
    let delete: ModelActionFn = Box::new(delete);
    let (primary_label, primary_action): (&'static str, ModelActionFn) = if downloading {
        ("Cancel", cancel)
    } else {
        ("Download", download)
    };
    let mut actions = view().flex_row().gap(px(8.0)).items_center();
    if installed {
        // An installed model cannot download again; Delete is the only action.
        actions = actions.child(danger_button("Delete", delete));
    } else {
        actions = actions.child(primary_button(primary_label, primary_action));
    }

    let mut card = view()
        .flex_col()
        .gap(px(6.0))
        .p(px(12.0))
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(px(1.0))
        .border_color(move || theme().border)
        // Header: name + kind chip + state tag.
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .flex_wrap()
                .child(
                    text(name.clone())
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(chip(kind_label.clone()))
                .child(tag_dyn(
                    {
                        let state_text = state_text.clone();
                        move || model_state_label(&state_text).to_string()
                    },
                    {
                        let state_text = state_text.clone();
                        move || model_state_tone(&state_text)
                    },
                )),
        )
        // Resource rows: real storage first, then labeled estimates.
        .child(kv_row("Storage", storage_text))
        .child(kv_row("RAM (est.)", move || format_bytes_short(ram)))
        .child(kv_row("CPU", move || format!("{threads} threads")))
        .child(kv_row("GPU", {
            let gpu = gpu.clone();
            move || gpu.clone()
        }))
        .child(kv_row("Quality", {
            let intelligence = intelligence.clone();
            move || intelligence.clone()
        }))
        .child(kv_row("License · languages", move || {
            format!("{license} · {languages}")
        }));
    if downloading {
        card = card
            .child(meter(move || progress, Tone::Warning))
            .child(muted(move || format!("Downloading… {progress:.0}%")));
    }
    if let Some(message) = error {
        card = card.child(muted(move || format!("Error: {message}")));
    }
    if failed {
        card = card.child(caption(
            "The last download failed. Press Download to retry. The app discards partial files.",
        ));
    }
    card = card.child(actions);
    card.into_element()
}

fn ocr_section(draft: Signal<Value>, state: AppState) -> AnyElement {
    let provider = provider_select(
        state.clone(),
        draft,
        "ocr",
        Category::Ocr,
        &["ocr", "provider"],
        "OCR provider",
        "Local runs an app-managed PP-OCR model on this device. Built-in providers call their own API; Custom URL uses the configured URL.",
    );
    let state_for_local = state.clone();
    let local = provider_fields(draft, &["ocr", "provider"], "local", move || {
        view()
            .flex_col()
            .gap(px(8.0))
            .child(draft_field(
                draft,
                &["ocr", "model_id"],
                "Local OCR model id",
                Some("Catalog id of the local OCR model. Default: ppocr-en-mobile."),
                false,
            ))
            .child(local_models_subsection(
                state_for_local.clone(),
                draft,
                "ocr",
                "Local OCR model",
                "Runs on this device. Storage is measured from disk. RAM, CPU, GPU and quality notes are estimates.",
            ))
            .child(optional_fields(
                "ocr-local-extra",
                draft_number_field(
                    draft,
                    &["ocr", "threads"],
                    "Local threads",
                    Some("Intra-op threads for the local ONNX session."),
                    true,
                ),
            ))
            .into_element()
    });
    let remote_state = state;
    let remote = provider_not_local(draft, &["ocr", "provider"], move || {
        view()
            .flex_col()
            .gap(px(8.0))
            .child(custom_provider_fields(
                draft,
                &["ocr", "provider"],
                move || {
                    draft_field(
                        draft,
                        &["ocr", "endpoint"],
                        "OCR endpoint",
                        Some("Only cropped diff images are sent."),
                        false,
                    )
                    .into_element()
                },
            ))
            .child(field_row(
                view().child(draft_field(
                    draft,
                    &["ocr", "api_key_env"],
                    "OCR API key env var",
                    Some("Name of the env var holding the key."),
                    false,
                )),
            ))
            .child(remote_model_picker(
                remote_state.clone(),
                draft,
                "ocr",
                Category::Ocr,
                &["ocr", "model"],
                &["ocr", "provider"],
                "OCR model",
            ))
            .child(optional_fields(
                "ocr-http-extra",
                field_row(
                    view()
                        .child(draft_field(
                            draft,
                            &["ocr", "model"],
                            "Model name override",
                            Some("Optional manual model id; the dropdown lists fetched and suggested models."),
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
            ))
            .into_element()
    });
    panel(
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
            .child(provider)
            .child(local)
            .child(remote),
    )
    .into_element()
}

fn embeddings_section(draft: Signal<Value>, state: AppState) -> AnyElement {
    let provider = provider_select(
        state.clone(),
        draft,
        "embeddings",
        Category::Embeddings,
        &["embeddings", "provider"],
        "Embedding provider",
        "Local runs an app-managed model on this device. Built-in providers call their own API; Custom URL uses the configured URL.",
    );
    let state_for_local = state.clone();
    let local = provider_fields(draft, &["embeddings", "provider"], "local", move || {
        view()
            .flex_col()
            .gap(px(8.0))
            .child(draft_field(
                draft,
                &["embeddings", "model_id"],
                "Local embedding model id",
                Some("Catalog id of the local embedding model. Default: bge-small-en-v1.5."),
                false,
            ))
            .child(local_models_subsection(
                state_for_local.clone(),
                draft,
                "embeddings",
                "Local embedding models",
                "Run on this device. Storage is measured from disk. RAM, CPU, GPU and quality notes are estimates.",
            ))
            .child(embedding_model_notice(state_for_local.clone(), draft))
            .child(optional_fields(
                "embeddings-local-extra",
                draft_number_field(
                    draft,
                    &["embeddings", "threads"],
                    "Local threads",
                    Some("Intra-op threads for the local ONNX session."),
                    true,
                ),
            ))
            .into_element()
    });
    let remote_state = state;
    let remote = provider_not_local(draft, &["embeddings", "provider"], move || {
        view()
            .flex_col()
            .gap(px(8.0))
            .child(custom_provider_fields(
                draft,
                &["embeddings", "provider"],
                move || {
                    draft_field(
                        draft,
                        &["embeddings", "endpoint"],
                        "Embedding endpoint",
                        None,
                        false,
                    )
                    .into_element()
                },
            ))
            .child(field_row(
                view().child(draft_field(
                    draft,
                    &["embeddings", "api_key_env"],
                    "Embedding API key env var",
                    Some("Name of the env var holding the key."),
                    false,
                )),
            ))
            .child(remote_model_picker(
                remote_state.clone(),
                draft,
                "embeddings",
                Category::Embeddings,
                &["embeddings", "model"],
                &["embeddings", "provider"],
                "Embedding model",
            ))
            .child(optional_fields(
                "embeddings-http-extra",
                field_row(
                    view()
                        .child(draft_field(
                            draft,
                            &["embeddings", "model"],
                            "Model name override",
                            Some("Optional manual model id; the dropdown lists fetched and suggested models."),
                            false,
                        ))
                        .child(draft_number_field(
                            draft,
                            &["embeddings", "dimensions"],
                            "Dimensions",
                            Some("0 uses the provider default."),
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
            ))
            .into_element()
    });
    panel(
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
            .child(provider)
            .child(local)
            .child(remote),
    )
    .into_element()
}

/// Renders `body` only while the provider at `path` equals `want`.
fn provider_fields(
    draft: Signal<Value>,
    path: &'static [&'static str],
    want: &'static str,
    body: impl Fn() -> AnyElement + 'static,
) -> AnyElement {
    // Depend on the provider value only, so typing in a field does not rebuild
    // the control and drop focus.
    let active = computed(move || {
        let raw = json_str(&draft.get(), path);
        let provider = if raw.trim().is_empty() {
            "local".to_string()
        } else {
            provider_catalog::normalized_provider(&raw).to_string()
        };
        provider == want
    });
    dynamic(move || {
        if !active.get() {
            return view().into_element();
        }
        body()
    })
}

/// Renders `body` for every remote (non-local) provider.
fn provider_not_local(
    draft: Signal<Value>,
    path: &'static [&'static str],
    body: impl Fn() -> AnyElement + 'static,
) -> AnyElement {
    let active = computed(move || {
        let raw = json_str(&draft.get(), path);
        let provider = if raw.trim().is_empty() {
            "local".to_string()
        } else {
            provider_catalog::normalized_provider(&raw).to_string()
        };
        provider != "local"
    });
    dynamic(move || {
        if !active.get() {
            return view().into_element();
        }
        body()
    })
}

/// Renders `body` only for the custom URL provider.
fn custom_provider_fields(
    draft: Signal<Value>,
    path: &'static [&'static str],
    body: impl Fn() -> AnyElement + 'static,
) -> AnyElement {
    let active = computed(move || provider_catalog::is_custom(&json_str(&draft.get(), path)));
    dynamic(move || {
        if !active.get() {
            return view().into_element();
        }
        body()
    })
}

/// Render one provider/models.dev catalog status row above the runtime panels.
fn provider_catalog_section(state: AppState) -> AnyElement {
    let status_state = state.clone();
    let refresh_state = state;
    subtle_panel(
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .flex_wrap()
            .child(
                view()
                    .flex_1()
                    .min_w(px(180.0))
                    .flex_col()
                    .gap(px(4.0))
                    .child(section_title("Provider catalog"))
                    .child(dynamic(move || {
                        let status = status_state.provider_catalog_status.get();
                        if status.loading {
                            return muted(|| "Refreshing provider metadata from models.dev…".to_string())
                                .into_element();
                        }
                        if let Some(error) = status.error {
                            return muted(move || {
                                format!(
                                    "models.dev refresh failed: {error}. Using cached or bundled metadata."
                                )
                            })
                            .into_element();
                        }
                        muted(|| {
                            "Provider and model metadata comes from models.dev. Cached refreshes are used before the bundled offline snapshot."
                                .to_string()
                        })
                        .into_element()
                    })),
            )
            .child(secondary_button("Refresh catalog", move || {
                refresh_state.refresh_provider_catalog()
            })),
    )
    .into_element()
}

/// Resolve the provider id shown in Settings with its section default.
fn resolved_provider(category: Category, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return if category == Category::Llm {
            provider_catalog::CUSTOM_PROVIDER
        } else {
            "local"
        }
        .to_string();
    }
    provider_catalog::normalized_provider(trimmed).to_string()
}

/// Provider dropdown shared by OCR, embeddings, and LLM. The catalog options
/// come from models.dev metadata; selecting a provider applies its default
/// API-key env var, model, and embedding dimensions.
fn provider_select(
    state: AppState,
    draft: Signal<Value>,
    section: &'static str,
    category: Category,
    path: &'static [&'static str],
    label: &'static str,
    hint: &'static str,
) -> impl IntoElement {
    let items_state = state.clone();
    let display_state = state.clone();
    let change_state = state.clone();
    let current = move || resolved_provider(category, &json_str(&draft.get(), path));
    let current_display = current;
    let control = select_control(
        label,
        move || {
            items_state
                .provider_catalog
                .get()
                .options(category)
                .iter()
                .map(|option| SelectItem::new(option.id.clone(), option.label.clone()))
                .collect()
        },
        move || Some(current()),
        move || {
            let selected = current_display();
            display_state
                .provider_catalog
                .get()
                .options(category)
                .iter()
                .find(|option| option.id == selected)
                .map(|option| option.label.clone())
                .unwrap_or(selected)
        },
        move |next| {
            let provider = provider_catalog::normalized_provider(&next).to_string();
            json_set(draft, path, Value::String(provider.clone()));
            change_state.apply_provider_defaults(section, category, &provider);
        },
    );
    // Load cached or bundled models.dev models once per provider when the
    // section appears or the provider changes. Fetch models refreshes the
    // provider shard from models.dev on demand.
    let effect_state = state;
    let effect_current = current;
    effect(move || {
        let provider = effect_current();
        if provider == "local" || provider_catalog::is_custom(&provider) {
            return;
        }
        let key = format!("{section}:{provider}");
        if !effect_state.provider_models.get().contains_key(&key) {
            effect_state.ensure_provider_models(section);
        }
    });
    form_field(label, Some(hint), control)
}

/// Remote model dropdown backed by models.dev metadata, with a Fetch models
/// button, selected-model details, and load/refresh status.
fn remote_model_picker(
    state: AppState,
    draft: Signal<Value>,
    section: &'static str,
    category: Category,
    model_path: &'static [&'static str],
    provider_path: &'static [&'static str],
    label: &'static str,
) -> impl IntoElement {
    let items_state = state.clone();
    let display_state = state.clone();
    let status_state = state.clone();
    let meta_state = state.clone();
    let change_state = state.clone();
    let visible_state = state;
    let items = move || {
        let value = draft.get();
        let provider = resolved_provider(category, &json_str(&value, provider_path));
        let current = json_str(&value, model_path);
        let models = items_state
            .provider_models
            .get()
            .get(&format!("{section}:{provider}"))
            .filter(|entry| entry.provider == provider)
            .map(|entry| entry.models.clone())
            .unwrap_or_default();
        backend_providers::merge_models(models, &current)
            .into_iter()
            .map(|model| SelectItem::new(model.id, model.label))
            .collect()
    };
    let value = move || {
        let current = json_str(&draft.get(), model_path);
        (!current.trim().is_empty()).then_some(current)
    };
    let display = move || {
        let value = draft.get();
        let provider = resolved_provider(category, &json_str(&value, provider_path));
        let current = json_str(&value, model_path);
        if current.trim().is_empty() {
            return "Choose model".to_string();
        }
        let models = display_state
            .provider_models
            .get()
            .get(&format!("{section}:{provider}"))
            .filter(|entry| entry.provider == provider)
            .map(|entry| entry.models.clone())
            .unwrap_or_default();
        backend_providers::merge_models(models, &current)
            .into_iter()
            .find(|model| model.id == current)
            .map(|model| model.label)
            .unwrap_or(current)
    };
    let control = select_control(label, items, value, display, move |next| {
        json_set(draft, model_path, Value::String(next.clone()));
        if category == Category::Embeddings {
            let value = draft.get();
            let provider = resolved_provider(category, &json_str(&value, provider_path));
            let map = change_state.provider_models.get();
            let output = map
                .get(&format!("{section}:{provider}"))
                .filter(|entry| entry.provider == provider)
                .and_then(|entry| entry.models.iter().find(|model| model.id == next))
                .and_then(|model| model.output);
            if let Some(output) = output {
                json_set(
                    draft,
                    &["embeddings", "dimensions"],
                    Value::Number(output.into()),
                );
            }
        }
    });
    let metadata = dynamic(move || {
        let value = draft.get();
        let provider = resolved_provider(category, &json_str(&value, provider_path));
        let current = json_str(&value, model_path);
        if current.trim().is_empty() {
            return view().into_element();
        }
        let models = meta_state
            .provider_models
            .get()
            .get(&format!("{section}:{provider}"))
            .filter(|entry| entry.provider == provider)
            .map(|entry| entry.models.clone())
            .unwrap_or_default();
        let Some(model) = backend_providers::merge_models(models, &current)
            .into_iter()
            .find(|model| model.id == current)
        else {
            return view().into_element();
        };
        let mut parts = vec![model.id.clone()];
        if let Some(context) = model.context {
            parts.push(format!("{context} context"));
        }
        if let Some(output) = model.output {
            if category == Category::Embeddings {
                parts.push(format!("{output} dimensions"));
            } else {
                parts.push(format!("{output} max output"));
            }
        }
        if model.vision {
            parts.push("vision".into());
        }
        if model.tools {
            parts.push("tools".into());
        }
        if let Some(status) = model.status {
            parts.push(status);
        }
        let summary = parts.join(" · ");
        muted(move || summary.clone()).into_element()
    });
    let status = dynamic(move || {
        let value = status_state.config_draft.get();
        let provider = resolved_provider(category, &json_str(&value, provider_path));
        let map = status_state.provider_models.get();
        let Some(entry) = map
            .get(&format!("{section}:{provider}"))
            .filter(|entry| entry.provider == provider)
        else {
            return view().into_element();
        };
        if entry.loading {
            return muted(|| "Loading models…".to_string()).into_element();
        }
        if let Some(error) = entry.error.clone() {
            return muted(move || format!("Model list error: {error}")).into_element();
        }
        let count = entry.models.len();
        if count > 0 {
            return muted(move || format!("{count} models from models.dev")).into_element();
        }
        view().into_element()
    });
    let fetch_button = dynamic(move || {
        let value = draft.get();
        let provider = resolved_provider(category, &json_str(&value, provider_path));
        if provider == "local" || provider_catalog::is_custom(&provider) {
            return view().into_element();
        }
        let fetch_state = visible_state.clone();
        secondary_button("Fetch models", move || {
            fetch_state.fetch_provider_models(section)
        })
        .into_element()
    });
    view()
        .flex_col()
        .gap(px(4.0))
        .child(form_field(
            label,
            None,
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(view().flex_1().min_w(px(180.0)).child(control))
                .child(fetch_button),
        ))
        .child(metadata)
        .child(status)
}

/// Wrapping row for form fields.
fn field_row(children: impl IntoElement) -> impl IntoElement {
    view().flex_row().gap(px(10.0)).flex_wrap().child(children)
}

/// Optional provider fields, collapsed by default so setup stays short.
fn optional_fields(id: &'static str, body: impl IntoElement + 'static) -> impl IntoElement {
    let open = signal(Vec::<SharedString>::new());
    disclosure(
        id,
        "Additional fields",
        open,
        view().flex_col().gap(px(8.0)).pt(px(8.0)).child(body),
    )
}

/// Which model id each provider section uses, so its notice names the exact
/// model the section will run.
fn configured_model_id(state: &AppState, section: &str) -> String {
    let path = if section == "ocr" {
        vec!["ocr", "model_id"]
    } else {
        vec!["embeddings", "model_id"]
    };
    let draft = state.config_draft.get();
    let id = json_str(&draft, &path);
    if !id.is_empty() {
        return id;
    }
    // An empty id falls back to the section's own default, never the other
    // section's model: an embedding id can never satisfy the OCR card.
    if section == "ocr" {
        crate::daemon::models::DEFAULT_OCR_MODEL.to_string()
    } else {
        crate::daemon::models::DEFAULT_EMBEDDING_MODEL.to_string()
    }
}

/// Dimension-change notice: switching local embedding models changes vector
/// dimensions; the vector store ignores mismatched records.
fn embedding_model_notice(state: AppState, draft: Signal<Value>) -> AnyElement {
    dynamic(move || {
        let provider = json_str(&draft.get(), &["embeddings", "provider"]);
        if provider != "local" {
            return view().into_element();
        }
        let model_id = configured_model_id(&state, "embeddings");
        let dimensions = crate::daemon::models::entry(&model_id)
            .map(|entry| entry.dimensions)
            .unwrap_or(0);
        muted(move || {
            format!(
                "Local model '{model_id}' outputs {dimensions}-dimension vectors. Switching models does not re-index old vectors. The vector store ignores records with different dimensions."
            )
        })
        .into_element()
    })
}

fn vector_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
    )
    .into_element()
}

fn database_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
    ).into_element()
}

fn llm_section(draft: Signal<Value>, state: AppState) -> AnyElement {
    let provider = provider_select(
        state.clone(),
        draft,
        "llm",
        Category::Llm,
        &["llm", "provider"],
        "LLM provider",
        "Built-in providers call their own API. Custom URL uses an OpenAI-compatible chat completions endpoint.",
    );
    let custom = custom_provider_fields(draft, &["llm", "provider"], move || {
        draft_field(
            draft,
            &["llm", "endpoint"],
            "LLM endpoint",
            Some("OpenAI-compatible chat completions endpoint."),
            false,
        )
        .into_element()
    });
    panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("LLM"))
            .child(provider)
            .child(custom)
            .child(field_row(
                view().child(draft_field(
                    draft,
                    &["llm", "api_key_env"],
                    "LLM API key env var",
                    Some("Name of the env var holding the key."),
                    false,
                )),
            ))
            .child(remote_model_picker(
                state,
                draft,
                "llm",
                Category::Llm,
                &["llm", "model"],
                &["llm", "provider"],
                "LLM model",
            ))
            .child(optional_fields(
                "llm-http-extra",
                field_row(
                    view()
                        .child(draft_field(
                            draft,
                            &["llm", "model"],
                            "Model name override",
                            Some("Optional manual model id; the dropdown lists fetched and suggested models."),
                            false,
                        ))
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
            )),
    )
    .into_element()
}

fn descriptions_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
    )
    .into_element()
}

fn chat_config_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
    ).into_element()
}

fn mcp_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
    )
    .into_element()
}

fn memory_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
    ).into_element()
}

fn web_search_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
    )
    .into_element()
}

fn gui_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
            .child(quick_presets_field(draft)),
    )
    .into_element()
}

fn quick_presets_field(draft: Signal<Value>) -> impl IntoElement {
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
                return muted(move || "No quick presets configured.".into()).into_element();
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
        }))
}

fn diff_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
    )
    .into_element()
}

fn daemon_section(draft: Signal<Value>) -> AnyElement {
    panel(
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
    )
    .into_element()
}

fn settings_owner_links(state: AppState) -> AnyElement {
    let projects_state = state.clone();
    let summaries_state = state;
    panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Automation owners"))
            .child(caption(
                "Project tracking rules live in Projects and summary schedules live in Summaries. Settings links to both owners instead of duplicating their forms.",
            ))
            .child(
                view()
                    .flex_row()
                    .gap(px(8.0))
                    .flex_wrap()
                    .child(secondary_button(
                        "Open Projects tracking rules",
                        move || {
                            projects_state.page.set(Page::Projects);
                            projects_state.projects_tab.set("rules");
                        },
                    ))
                    .child(secondary_button(
                        "Open Summaries schedule",
                        move || {
                            summaries_state.page.set(Page::Summaries);
                            summaries_state.summaries_tab.set("settings");
                        },
                    )),
            ),
    )
    .into_element()
}

pub fn settings(state: AppState) -> impl IntoElement {
    let draft = state.config_draft;
    let status = state.save_status;
    let error = state.config_error;
    let save = state.clone();
    let reload = state.clone();
    let refresh_state = state.clone();
    let tabs = state.settings_tab;
    let content_state = state;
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
                    .child(
                        view().flex_1().min_w(px(180.0)).child(muted(move || {
                            if draft.get().is_null() {
                                "Loading config.json…".into()
                            } else {
                                "Draft is validated on save; secrets are redacted in this form."
                                    .into()
                            }
                        })),
                    )
                    .child(
                        view()
                            .flex_row()
                            .gap(px(8.0))
                            .flex_wrap()
                            .child(primary_button("Save config", move || save.save_config()))
                            .child(secondary_button("Reload", move || reload.reload_config()))
                            .child(secondary_button("Refresh snapshot", move || refresh_state.refresh())),
                    ),
            ),
        )
        .child(tabs_bar(tabs, "Settings sections", SETTINGS_TABS))
        .child(dynamic(move || {
            let draft = content_state.config_draft;
            if !content_state.config_loaded.get() || draft.get_untracked().is_null() {
                return panel(
                    view().child(muted(move || "Loading config.json…".into())),
                )
                .into_element();
            }
            match tabs.get() {
                "models" => view()
                    .flex_col()
                    .gap(px(12.0))
                    .child(provider_catalog_section(content_state.clone()))
                    .child(runtime_section(content_state.clone()))
                    .child(ocr_section(draft, content_state.clone()))
                    .child(embeddings_section(draft, content_state.clone()))
                    .child(vector_section(draft))
                    .child(llm_section(draft, content_state.clone()))
                    .into_element(),
                "automations" => view()
                    .flex_col()
                    .gap(px(12.0))
                    .child(descriptions_section(draft))
                    .child(memory_section(draft))
                    .child(settings_owner_links(content_state.clone()))
                    .into_element(),
                "integrations" => view()
                    .flex_col()
                    .gap(px(12.0))
                    .child(database_section(draft))
                    .child(chat_config_section(draft))
                    .child(mcp_section(draft))
                    .child(web_search_section(draft))
                    .into_element(),
                "desktop-daemon" => view()
                    .flex_col()
                    .gap(px(12.0))
                    .child(gui_section(draft))
                    .child(daemon_section(draft))
                    .into_element(),
                _ => view()
                    .flex_col()
                    .gap(px(12.0))
                    .child(subtle_panel(status_chips(draft)))
                    .child(capture_section(draft))
                    .child(diff_section(draft))
                    .into_element(),
            }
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
    let status = state.save_status;
    let tabs = state.privacy_tab;
    let content_state = state;
    view()
        .flex_col()
        .gap(px(16.0))
        .child(heading(
            "Privacy / Data",
            "Privacy rules, retention mode, local data controls and skip events. Skipped windows are recorded as observations only.",
        ))
        .child(status_banner(status))
        .child(tabs_bar(tabs, "Privacy / Data sections", PRIVACY_TABS))
        .child(dynamic(move || match tabs.get() {
            "audit" => skip_audit_panel(content_state.snapshot, content_state.snapshot).into_element(),
            "local-data" => {
                let data_dir = crate::adapters::runtime::paths_from_env()
                    .data_dir
                    .display()
                    .to_string();
                let config_path = crate::adapters::runtime::paths_from_env()
                    .config_path
                    .display()
                    .to_string();
                let export = content_state.clone();
                let delete = content_state.clone();
                let confirm = content_state.confirm_delete;
                local_data_panel(data_dir, config_path, export, delete, confirm).into_element()
            }
            _ => privacy_settings_panel(content_state.config_draft, content_state.clone()).into_element(),
        }))
}

fn local_data_panel(
    data_dir: String,
    config_path: String,
    export: AppState,
    delete: AppState,
    confirm: Signal<bool>,
) -> impl IntoElement {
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
                    .child(primary_button("Export snapshot", move || {
                        export.export_data()
                    }))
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
            .child(view().flex_1().min_w(px(180.0)).child(muted(move || {
                if confirm.get() {
                    "Press Confirm delete log to remove the local event log. Stop the daemon first."
                        .into()
                } else {
                    "Export writes a redacted snapshot JSON file; deletion is irreversible.".into()
                }
            }))),
    )
}

fn privacy_settings_panel(draft: Signal<Value>, save_privacy: AppState) -> impl IntoElement {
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
    )
}

fn skip_audit_counts(events: &[Value]) -> (usize, Vec<(String, usize)>) {
    let mut skipped = 0usize;
    let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut seen_runs: std::collections::HashSet<String> = std::collections::HashSet::new();
    for event in events {
        let kind = event_kind(event);
        if kind != "capture_skipped" && kind != "focus_observation" {
            continue;
        }
        let payload = event_payload(event);
        if payload.get("skips").is_some_and(|skips| skips.is_null())
            || (kind == "focus_observation"
                && payload.get("skips").is_none()
                && !payload
                    .get("skipped")
                    .is_some_and(|v| v.as_bool() == Some(true)))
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
        // A skipped run logs both a focus observation and a capture_skipped
        // event; count the run once.
        if let Some(run_id) = payload
            .get("run_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            && !seen_runs.insert(run_id.to_string())
        {
            continue;
        }
        skipped += 1;
        let reason = skipped_reason(payload);
        *reasons.entry(reason).or_default() += 1;
    }
    let mut ordered: Vec<(String, usize)> = reasons.into_iter().collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    (skipped, ordered)
}

fn skip_audit_panel(audit: SnapshotResource, snapshot: SnapshotResource) -> impl IntoElement {
    panel(
        view()
            .flex_col()
            .gap(px(8.0))
            .child(section_title("Skip audit (recent events)"))
            .child(dynamic(move || {
                let Some(s) = audit.get().flatten() else {
                    return empty_state(
                        "No snapshot yet",
                        "Waiting for the daemon snapshot or local event log.",
                    )
                    .into_element();
                };
                let (skipped, ordered) = skip_audit_counts(&s.events);
                let runtime = snapshot
                    .get()
                    .flatten()
                    .and_then(|s| s.dashboard.get("today")?.get("skipped")?.as_u64())
                    .unwrap_or(skipped as u64);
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
                                .child(
                                    text(format!("{pct:.0}%"))
                                        .text_size(px(11.0))
                                        .into_element(),
                                )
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
                            .child(stat_tile(
                                "Skipped observations",
                                {
                                    let value = skipped.to_string();
                                    move || value.clone()
                                },
                                move || "in the current log tail".into(),
                            ))
                            .child(stat_tile(
                                "Skipped today",
                                move || runtime.to_string(),
                                move || "daemon dashboard tally".into(),
                            ))
                            .child(stat_tile(
                                "Distinct reasons",
                                {
                                    let value = ordered.len().to_string();
                                    move || value.clone()
                                },
                                move || "grouped skip policies".into(),
                            )),
                    )
                    .child(if ordered.is_empty() {
                        empty_state(
                            "No skipped observations",
                            "Skip events appear here when a privacy rule prevents capture.",
                        )
                        .into_element()
                    } else {
                        table_shell(&["Reason", "Count", "Share"], &[200.0, 60.0, 0.0], rows)
                    })
                    .into_element()
            })),
    )
}
