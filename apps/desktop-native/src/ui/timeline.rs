//! Screen memory Timeline: a dominant screenshot stage, one expandable
//! activity section for the selected block, and a selectable 24-hour bar at
//! the bottom of the viewport.
//!
//! Motion inventory:
//! - Capture stage switch: the screenshot updates in place when the focused
//!   run changes; no cross-fade, so selection stays immediate and
//!   reduced-motion safe.
//! - Activity disclosure: the header
//!   chevron rotates 180 degrees over 180 ms ease-out; the panel reveals with
//!   the native critically damped spring. Reduced motion disables both.
//! - Activity block hover/focus/selection: 120 ms opacity transition and an
//!   immediate ring; transitions are skipped under reduced motion.
//! - Changed-region overlay: hover or focus on a region block blurs and
//!   darkens the screenshot background over 140 ms ease-out and shows the
//!   region's extracted text panel immediately. Reduced motion skips the
//!   filter transition. Region outlines use a 120 ms color transition.
//! - Native tooltip on activity blocks: 150 ms pointer delay, immediate on
//!   keyboard focus, no custom entrance animation.
//! - Live snapshot refresh: no animation; summaries, events and counts update
//!   in place every five seconds.
//! - Screenshot viewer: existing modal overlay with immediate open and close.
//! - Buttons and fields: existing hover, press and focus states.

use nsh_base::{button, theme};
use nsh_core::{element::ImageSrc, prelude::*};
use serde_json::Value;

use crate::backend::timeline as selection;
use crate::backend::{AppState, captures::RunMedia};
use crate::daemon::activity::{ActivityBlock, ActivityStatus};
use crate::daemon::diff::Rect;
use crate::ui::activity;
use crate::ui::compact_window;
use crate::ui::components::{
    Icon, TabSpec, Tone, chip, disclosure, empty_state, field, icon_button, modal_overlay, muted,
    primary_button_enabled, secondary_button, section_title, status_banner, subtle_panel,
    table_shell, tabs_bar, tag, text_field,
};
use crate::ui::events::{
    event_tone, find_capture_run, kind as event_kind, kind_label, local_time, local_time_short,
    payload as event_payload, summarize_event, time as event_time, truncate,
};

const TIMELINE_STATUS_TABS: &[TabSpec] = &[
    TabSpec {
        key: "all",
        label: "All statuses",
    },
    TabSpec {
        key: "captured",
        label: "Captured",
    },
    TabSpec {
        key: "idle",
        label: "Idle",
    },
    TabSpec {
        key: "skipped",
        label: "Skipped",
    },
    TabSpec {
        key: "pending",
        label: "Pending",
    },
];
const TIMELINE_REGION_TABS: &[TabSpec] = &[
    TabSpec {
        key: "all",
        label: "Any regions",
    },
    TabSpec {
        key: "with",
        label: "With changed regions",
    },
    TabSpec {
        key: "without",
        label: "Without changed regions",
    },
];

/// Local midnight as one concrete instant. Ambiguous midnights (DST fall
/// back) take the earliest occurrence so consecutive days stay contiguous.
/// When midnight does not exist (DST spring forward), derive it from local
/// noon minus twelve hours.
fn local_midnight_ms(date: chrono::NaiveDate) -> Option<i64> {
    let midnight = date.and_hms_opt(0, 0, 0)?.and_local_timezone(chrono::Local);
    if let Some(resolved) = midnight.earliest() {
        return Some(resolved.timestamp_millis());
    }
    let noon = date
        .and_hms_opt(12, 0, 0)?
        .and_local_timezone(chrono::Local)
        .earliest()?;
    Some((noon - chrono::Duration::hours(12)).timestamp_millis())
}

fn local_day_bounds(raw: &str) -> Option<(i64, i64)> {
    let date = chrono::NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d").ok()?;
    let start = local_midnight_ms(date)?;
    let next = date.checked_add_days(chrono::Days::new(1))?;
    let end = local_midnight_ms(next)?;
    Some((start, end))
}

fn timeline_rows(state: &AppState) -> Option<Vec<selection::CaptureListRow>> {
    let snapshot = state.snapshot.get().flatten()?;
    let (day_start, day_end) = local_day_bounds(&state.timeline_day.get())?;
    let app = state.timeline_app_filter.get().trim().to_lowercase();
    let project = state.timeline_project_filter.get().trim().to_lowercase();
    let status = state.timeline_status_filter.get();
    let region = state.timeline_region_filter.get();
    let ocr_query = state.timeline_ocr_query.get();
    let ocr_query = ocr_query.trim();
    let ocr_matches: Option<std::collections::HashSet<String>> = if ocr_query.is_empty() {
        None
    } else {
        Some(
            crate::daemon::insight::search_capture_events(&snapshot.events, ocr_query, 32)
                .into_iter()
                .filter_map(|item| {
                    item.get("run_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect(),
        )
    };
    let mut rows = selection::capture_list(&snapshot.events);
    rows.retain(|row| {
        if row.time_ms < day_start || row.time_ms >= day_end {
            return false;
        }
        if !app.is_empty() {
            let haystack = format!("{} {}", row.app_class, row.window_title).to_lowercase();
            if !haystack.contains(&app) {
                return false;
            }
        }
        if !project.is_empty() && !row.project.to_lowercase().contains(&project) {
            return false;
        }
        if status != "all" && row.status != status {
            return false;
        }
        match region {
            "with" if row.regions == 0 => return false,
            "without" if row.regions != 0 => return false,
            _ => {}
        }
        if let Some(matches) = &ocr_matches
            && !matches.contains(&row.run_id)
        {
            return false;
        }
        true
    });
    Some(rows)
}

fn activity_tone(status: ActivityStatus) -> Tone {
    match status {
        ActivityStatus::Inactive => Tone::Neutral,
        ActivityStatus::Skipped | ActivityStatus::Pending => Tone::Warning,
        ActivityStatus::Processed => Tone::Success,
    }
}

/// Fit an image of `width` × `height` inside a bounded box while preserving
/// its aspect ratio.
fn fit_dims(width: u32, height: u32, max_width: f32, max_height: f32) -> (f32, f32) {
    if width == 0 || height == 0 {
        return (max_width.min(640.0), max_height.min(420.0));
    }
    let ratio = width as f32 / height as f32;
    if ratio >= max_width / max_height {
        (max_width, (max_width / ratio).max(1.0))
    } else {
        ((max_height * ratio).max(1.0), max_height)
    }
}

/// A retained full screenshot, opened by the viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StageImage {
    run_id: String,
    path: String,
    width: u32,
    height: u32,
    bytes: usize,
}

/// One changed region marked over the full-frame stage, with its joined
/// extracted text entries.
#[derive(Clone, Debug, PartialEq)]
struct StageRegion {
    region: Rect,
    crop_path: Option<String>,
    ocr: Vec<selection::RunOcr>,
}

/// The dominant full-frame stage for one capture run. A retained full
/// screenshot is the background. When only crops were kept, the stage uses
/// the original frame geometry and maps the retained changed regions.
#[derive(Clone, Debug, PartialEq)]
struct StageView {
    run_id: String,
    frame: Option<StageImage>,
    width: u32,
    height: u32,
    bytes: usize,
    regions: Vec<StageRegion>,
}

/// Which region block currently owns the hover or keyboard focus. The
/// geometry, not the list position, identifies the region: a refreshed
/// region list can reorder or insert entries without retargeting the
/// highlight.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StageFocus {
    run_id: SharedString,
    region: Rect,
}

fn selected_block(state: &AppState) -> Option<ActivityBlock> {
    let anchor = state.effective.get();
    state.snapshot.with(|value| {
        let snapshot = value.and_then(|inner| inner.as_ref())?;
        selection::block_for_time(&snapshot.activity, anchor.time_ms?).cloned()
    })
}

fn stage(state: AppState, lightbox: Signal<Option<StageImage>>, compact: Memo<bool>) -> AnyElement {
    let header_state = state.clone();
    let hover_region = signal(None::<StageFocus>);
    let focus_region = signal(None::<StageFocus>);
    let panel_focused = signal(false);
    let canvas_area = signal((780.0_f32, 400.0_f32));
    // Focus leaving the whole stage closes the keyboard-driven details panel.
    // Moving between the region block and the panel stays inside it.
    let stage_ref = element_ref();
    stage_ref.on_focus_out(move || focus_region.set(None));
    view()
        .flex_col()
        .gap(px(10.0))
        .style_with(move |s| {
            if compact.get() {
                s.p(px(12.0))
            } else {
                s.p(px(16.0))
            }
        })
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(px(1.0))
        .border_color(move || theme().border)
        .flex_1()
        .min_h(px(140.0))
        .min_w(px(0.0))
        .child(dynamic(move || stage_header(header_state.clone())))
        .child(dynamic(move || {
            stage_body(
                state.clone(),
                lightbox,
                hover_region,
                focus_region,
                panel_focused,
                canvas_area,
                stage_ref,
            )
        }))
        .into_element()
}

fn stage_header(state: AppState) -> AnyElement {
    let snapshot_resource = state.snapshot;
    snapshot_resource.with(move |value| {
        let Some(snapshot) = value.and_then(|inner| inner.as_ref()) else {
            return view()
                .flex_col()
                .gap(px(6.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(section_title("Screenshot stage"))
                        .child(
                            text("Waiting for local snapshot")
                                .text_size(px(11.0))
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(timeline_history_bar(state))
                .into_element();
        };
        let anchor = state.effective.get();
        let block = anchor
            .time_ms
            .and_then(|time_ms| selection::block_for_time(&snapshot.activity, time_ms))
            .cloned();
        let runs = selection::capture_runs(&snapshot.events);
        let block_runs = block
            .as_ref()
            .map(|block| selection::runs_in_block(&runs, block, snapshot.activity.window_end_ms))
            .unwrap_or_default();
        let current_pos = anchor
            .run_id
            .as_ref()
            .and_then(|run_id| block_runs.iter().position(|run| &run.run_id == run_id));

        let mut meta: Vec<AnyElement> = vec![section_title("Screenshot stage").into_element()];
        if let Some(block) = &block {
            meta.push(
                tag(
                    activity::status_label(block.status),
                    activity_tone(block.status),
                )
                .into_element(),
            );
        }

        let position = match &block {
            Some(_) if !block_runs.is_empty() => match current_pos {
                Some(index) => format!("Run {} of {} in block", index + 1, block_runs.len()),
                None => format!(
                    "{} run{} in block",
                    block_runs.len(),
                    if block_runs.len() == 1 { "" } else { "s" }
                ),
            },
            Some(_) => "No capture run in this block".into(),
            None => String::new(),
        };

        let prev_target = current_pos
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| block_runs.get(index))
            .map(|run| run.run_id.clone());
        let next_target = current_pos
            .and_then(|index| block_runs.get(index + 1))
            .map(|run| run.run_id.clone());

        view()
            .flex_col()
            .gap(px(6.0))
            .flex_shrink_0()
            .w_full()
            .min_w(px(0.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .flex_wrap()
                    .w_full()
                    .min_w(px(0.0))
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .flex_wrap()
                            .children(meta),
                    )
                    .child(stage_nav_controls(
                        state.clone(),
                        state.clone(),
                        prev_target,
                        next_target,
                        position,
                    )),
            )
            .child(timeline_history_bar(state))
            .into_element()
    })
}

fn stage_nav_controls(
    prev_state: AppState,
    next_state: AppState,
    prev_target: Option<String>,
    next_target: Option<String>,
    position: String,
) -> AnyElement {
    let prev_enabled = prev_target.is_some();
    let next_enabled = next_target.is_some();
    view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .when(!position.is_empty(), |row| {
            row.child(
                text(position)
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
            )
        })
        .child(icon_button(
            "Previous capture in block",
            Icon::ChevronLeft,
            move || prev_enabled,
            move || {
                if let Some(run_id) = prev_target.clone() {
                    prev_state.select_run(run_id);
                }
            },
        ))
        .child(icon_button(
            "Next capture in block",
            Icon::ChevronRight,
            move || next_enabled,
            move || {
                if let Some(run_id) = next_target.clone() {
                    next_state.select_run(run_id);
                }
            },
        ))
        .into_element()
}

fn same_rect(a: &Rect, b: &Rect) -> bool {
    a.x == b.x && a.y == b.y && a.width == b.width && a.height == b.height
}

fn push_unique_rect(rects: &mut Vec<Rect>, rect: Rect) {
    if !rects.iter().any(|existing| same_rect(existing, &rect)) {
        rects.push(rect);
    }
}

fn clamped_region(rect: &Rect, width: u32, height: u32) -> Option<Rect> {
    if rect.width == 0 || rect.height == 0 || rect.x >= width || rect.y >= height {
        return None;
    }
    Some(Rect {
        x: rect.x,
        y: rect.y,
        width: rect.width.min(width - rect.x),
        height: rect.height.min(height - rect.y),
    })
}

/// Match a manifest crop to the existing crop file the media loader found.
fn media_crop_path(media: &RunMedia, manifest: &selection::RunCrop) -> Option<String> {
    media.crops.iter().find_map(|crop| {
        if crop.path == manifest.path {
            return Some(crop.path.clone());
        }
        let current = std::path::Path::new(&crop.path).file_name()?;
        let stored = std::path::Path::new(&manifest.path).file_name()?;
        (current == stored).then(|| crop.path.clone())
    })
}

fn stage_retention_note(details: Option<&selection::RunDetails>) -> String {
    match details.and_then(|details| details.retention_mode.as_deref()) {
        Some("cropped_diff") => {
            "Full screenshot was not retained: cropped_diff stores changed regions only. The stage maps the retained regions on the original frame; hover or focus a region for extracted text.".into()
        }
        Some("curated") => {
            "Full screenshot was not retained: the curated original was removed or expired. Hover or focus a retained region for extracted text.".into()
        }
        Some("full_frame") => {
            "Full screenshot file is missing for this run. Hover or focus a retained region for extracted text.".into()
        }
        _ => {
            "Full screenshot was not retained for this run. Hover or focus a retained region for extracted text.".into()
        }
    }
}

fn build_stage(media: &RunMedia, details: Option<&selection::RunDetails>) -> Option<StageView> {
    let original_width = details
        .and_then(|details| details.original_width)
        .filter(|width| *width > 0);
    let original_height = details
        .and_then(|details| details.original_height)
        .filter(|height| *height > 0);

    let frame = media.frame.as_ref().and_then(|frame| {
        let path = frame.path.trim();
        if path.is_empty() {
            return None;
        }
        let width = (frame.width > 0)
            .then_some(frame.width)
            .or(original_width)?;
        let height = (frame.height > 0)
            .then_some(frame.height)
            .or(original_height)?;
        Some(StageImage {
            run_id: media.run_id.clone(),
            path: path.to_string(),
            width,
            height,
            bytes: frame.bytes,
        })
    });
    let width = original_width.or_else(|| frame.as_ref().map(|frame| frame.width))?;
    let height = original_height.or_else(|| frame.as_ref().map(|frame| frame.height))?;

    let mut source_regions: Vec<Rect> = Vec::new();
    if let Some(details) = details {
        for region in &details.diff_regions {
            push_unique_rect(&mut source_regions, region.clone());
        }
        for crop in &details.crops {
            push_unique_rect(&mut source_regions, crop.region.clone());
        }
        for entry in &details.ocr {
            if let Some(region) = &entry.region {
                push_unique_rect(&mut source_regions, region.clone());
            }
        }
    }

    const MAX_STAGE_REGIONS: usize = 32;
    let mut regions: Vec<StageRegion> = Vec::new();
    for source in source_regions.into_iter().take(MAX_STAGE_REGIONS) {
        let Some(stage_region) = build_stage_region(media, details, &source, width, height) else {
            continue;
        };
        if regions
            .iter()
            .any(|existing| same_rect(&existing.region, &stage_region.region))
        {
            continue;
        }
        regions.push(stage_region);
    }

    // A single-region run may have older OCR events without region links.
    if regions.len() == 1
        && let Some(details) = details
    {
        for entry in &details.ocr {
            if entry.region.is_none() && entry.crop_path.is_none() && entry.crop_sha256.is_none() {
                regions[0].ocr.push(entry.clone());
            }
        }
    }

    if frame.is_none() && regions.is_empty() {
        return None;
    }
    let bytes = frame
        .as_ref()
        .map(|frame| frame.bytes)
        .unwrap_or_else(|| media.crops.iter().map(|crop| crop.bytes).sum());
    Some(StageView {
        run_id: media.run_id.clone(),
        frame,
        width,
        height,
        bytes,
        regions,
    })
}

fn build_stage_region(
    media: &RunMedia,
    details: Option<&selection::RunDetails>,
    source: &Rect,
    width: u32,
    height: u32,
) -> Option<StageRegion> {
    let region = clamped_region(source, width, height)?;
    let manifest_crop = details.and_then(|details| {
        details
            .crops
            .iter()
            .find(|crop| same_rect(&crop.region, source))
    });
    let crop_path = manifest_crop.and_then(|crop| media_crop_path(media, crop));
    let mut ocr: Vec<selection::RunOcr> = Vec::new();
    if let Some(details) = details {
        for entry in &details.ocr {
            let by_region = entry.region.as_ref().is_some_and(|entry_region| {
                same_rect(entry_region, source) || same_rect(entry_region, &region)
            });
            let by_crop = entry
                .crop_path
                .as_deref()
                .is_some_and(|path| manifest_crop.is_some_and(|crop| crop.path == path))
                || entry
                    .crop_sha256
                    .as_deref()
                    .is_some_and(|sha| manifest_crop.is_some_and(|crop| crop.sha256 == sha));
            if by_region || by_crop {
                ocr.push(entry.clone());
            }
        }
    }
    Some(StageRegion {
        region,
        crop_path,
        ocr,
    })
}

fn time_ms_label(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}

fn details_time(details: &selection::RunDetails) -> Option<String> {
    details
        .captured_at
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(local_time)
        .or_else(|| details.time_ms.map(time_ms_label))
}

fn ocr_meta(entry: &selection::RunOcr) -> String {
    let mut parts = Vec::new();
    if entry.confidence > 0.0 {
        parts.push(format!("{:.0}%", entry.confidence * 100.0));
    }
    if !entry.language.is_empty() {
        parts.push(entry.language.clone());
    }
    if parts.is_empty() {
        "OCR".into()
    } else {
        format!("OCR · {}", parts.join(" · "))
    }
}

fn active_region_index(
    hover: Signal<Option<StageFocus>>,
    focus: Signal<Option<StageFocus>>,
    run_id: &str,
    regions: &[Rect],
) -> Option<usize> {
    let hovered = hover.get().filter(|focus| focus.run_id.as_str() == run_id);
    let focused = focus.get().filter(|focus| focus.run_id.as_str() == run_id);
    hovered.or(focused).and_then(|focus| {
        regions
            .iter()
            .position(|region| same_rect(region, &focus.region))
    })
}

fn region_rects(regions: &[StageRegion]) -> Vec<Rect> {
    regions.iter().map(|region| region.region.clone()).collect()
}

/// Whether the hover or focus marker points at this exact region.
fn region_focused(
    hover: Signal<Option<StageFocus>>,
    focus: Signal<Option<StageFocus>>,
    run_id: &str,
    region: &Rect,
) -> bool {
    let matches =
        |focus: &StageFocus| focus.run_id.as_str() == run_id && same_rect(&focus.region, region);
    hover.get().as_ref().is_some_and(matches) || focus.get().as_ref().is_some_and(matches)
}

fn panel_heading(label: &'static str) -> AnyElement {
    text(label)
        .text_size(px(10.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().muted_foreground)
        .into_element()
}

fn panel_detail(label: &'static str, value: String, compact: bool) -> AnyElement {
    let value = if compact {
        truncate(&value, 28)
    } else {
        truncate(&value, 48)
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(4.0))
        .bg(move || theme().muted.opacity(0.35))
        .flex_shrink_0()
        .max_w(px(if compact { 168.0 } else { 300.0 }))
        .child(
            text(label)
                .text_size(px(9.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
        )
        .into_element()
}

fn ocr_block_list(ocr: &[selection::RunOcr], limit: usize, compact: bool) -> AnyElement {
    let mut list = view().flex_col().gap(px(3.0)).w_full().min_w(px(0.0));
    if ocr.is_empty() {
        return list
            .child(
                text("No extracted text recorded for this region.")
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
            )
            .into_element();
    }
    for entry in ocr.iter().take(limit) {
        let collapsed = entry.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview = truncate(&collapsed, if compact { 140 } else { 220 });
        list = list.child(
            view()
                .flex_col()
                .gap(px(1.0))
                .w_full()
                .min_w(px(0.0))
                .flex_shrink_0()
                .child(
                    text(preview)
                        .text_size(px(11.0))
                        .text_color(move || theme().popover_foreground),
                )
                .child(
                    text(ocr_meta(entry))
                        .text_size(px(9.0))
                        .text_color(move || theme().muted_foreground),
                ),
        );
    }
    if ocr.len() > limit {
        list = list.child(
            text(format!(
                "+{} more text block{}",
                ocr.len() - limit,
                if ocr.len() - limit == 1 { "" } else { "s" }
            ))
            .text_size(px(10.0))
            .text_color(move || theme().muted_foreground),
        );
    }
    list.into_element()
}

fn stage_region_panel(
    stage: &StageView,
    index: usize,
    details: Option<&selection::RunDetails>,
    width: f32,
    max_height: f32,
    interactive: bool,
    panel_focused: Signal<bool>,
) -> AnyElement {
    let Some(region) = stage.regions.get(index) else {
        return view().into_element();
    };
    let compact = width < 620.0;
    let header = region_panel_header(region, index, stage.regions.len());
    let items = region_detail_items(stage, details, compact);
    let ocr_limit = if compact { 1 } else { 2 };
    let (ocr_w, details_w) = region_column_widths(width, compact);
    let ocr_column = view()
        .flex_col()
        .gap(px(4.0))
        .w(px(ocr_w))
        .min_w(px(0.0))
        .child(panel_heading("Extracted text"))
        .child(ocr_block_list(&region.ocr, ocr_limit, compact));
    let details_column = view()
        .flex_col()
        .gap(px(4.0))
        .w(px(details_w))
        .min_w(px(0.0))
        .child(panel_heading("Details"))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(4.0))
                .w_full()
                .min_w(px(0.0))
                .children(items),
        );
    let body = region_columns_body(compact, ocr_column, details_column);
    let body_max_h = (max_height - 76.0).max(0.0);
    view()
        .flex_col()
        .gap(px(6.0))
        .w(px(width))
        .max_h(px(max_height))
        .min_h(px(0.0))
        .p(px(10.0))
        .rounded(move || theme().radius)
        .bg(move || theme().popover)
        .border(px(1.0))
        .border_color(move || theme().border)
        .shadow_lg()
        .test_id("stage-region-panel")
        .child(header)
        .child(
            view()
                .w_full()
                .h(px(1.0))
                .flex_shrink_0()
                .bg(move || theme().border),
        )
        .child(
            scroll()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .max_h(px(body_max_h))
                // Keyboard focus reaches the panel only when the keyboard
                // opened it; the hover panel stays out of the tab order.
                .focusable(interactive)
                .accessible(interactive)
                .label("Region details")
                .test_id("region-details-scroll")
                .on_focus(move || panel_focused.set(true))
                .on_blur(move || panel_focused.set(false))
                .focus_visible(|style| {
                    style
                        .outline(px(2.0))
                        .outline_color(move || theme().ring)
                        .outline_offset(px(1.0))
                })
                .child(view().selectable(interactive).child(body)),
        )
        .child(dynamic(move || {
            if panel_focused.get() {
                text("Use the arrow keys to scroll. Drag to select text.")
                    .text_size(px(10.0))
                    .text_color(move || theme().muted_foreground)
                    .into_element()
            } else {
                view().into_element()
            }
        }))
        .into_element()
}

fn region_panel_header(region: &StageRegion, index: usize, total: usize) -> impl IntoElement {
    let mut header = view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .flex_wrap()
        .flex_shrink_0()
        .child(tag(
            format!("Region {} of {}", index + 1, total),
            Tone::Accent,
        ))
        .child(chip(format!(
            "{}×{} at {}, {}",
            region.region.width, region.region.height, region.region.x, region.region.y
        )));
    if region.crop_path.is_some() {
        header = header.child(tag("Crop retained", Tone::Neutral));
    }
    header
}

fn region_detail_items(
    stage: &StageView,
    details: Option<&selection::RunDetails>,
    compact: bool,
) -> Vec<AnyElement> {
    let mut items: Vec<AnyElement> = Vec::new();
    if let Some(details) = details {
        if let Some(when) = details_time(details) {
            items.push(panel_detail("Time", when, compact));
        }
        if let Some(title) = &details.window_title {
            items.push(panel_detail("Window", title.clone(), compact));
        }
        if let Some(class) = &details.app_class {
            items.push(panel_detail("App", class.clone(), compact));
        }
        let context: Vec<&str> = [
            details.process.as_deref(),
            details.browser_tab.as_deref(),
            details.terminal_cwd.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|value| !value.is_empty())
        .collect();
        if !context.is_empty() {
            items.push(panel_detail("Context", context.join(" · "), compact));
        }
        if let Some(workspace) = &details.workspace {
            items.push(panel_detail("Workspace", workspace.clone(), compact));
        }
        let mut capture = Vec::new();
        if let Some(trigger) = &details.trigger {
            capture.push(trigger.clone());
        }
        if let Some(mode) = &details.retention_mode {
            capture.push(mode.clone());
        }
        if !capture.is_empty() {
            items.push(panel_detail("Capture", capture.join(" · "), compact));
        }
        if let Some(changed) = details.changed_pixels {
            let mut changes = format!("{changed} px");
            if let Some(ratio) = details.changed_ratio {
                changes.push_str(&format!(" · {:.1}%", ratio * 100.0));
            }
            if let Some(regions) = details.regions {
                changes.push_str(&format!(
                    " · {regions} region{}",
                    if regions == 1 { "" } else { "s" }
                ));
            }
            items.push(panel_detail("Changes", changes, compact));
        }
    }
    let frame_label = if stage.frame.is_some() {
        "full frame"
    } else {
        "full frame not retained"
    };
    items.push(panel_detail(
        "Image",
        format!("{}×{} · {}", stage.width, stage.height, frame_label),
        compact,
    ));
    if let Some(details) = details
        && let (Some(width), Some(height)) = (details.original_width, details.original_height)
        && width > 0
        && height > 0
    {
        let stored = match details.original_stored {
            Some(true) => " · kept",
            Some(false) => " · not retained",
            None => "",
        };
        items.push(panel_detail(
            "Original",
            format!("{width}×{height}{stored}"),
            compact,
        ));
    }
    items
}

fn region_column_widths(width: f32, compact: bool) -> (f32, f32) {
    let content_w = (width - 20.0).max(80.0);
    if compact {
        (content_w, content_w)
    } else {
        let usable = (content_w - 21.0).max(80.0);
        let ocr_w = (usable * 0.38).clamp(100.0, 360.0);
        (ocr_w, (usable - ocr_w).max(80.0))
    }
}

fn region_columns_body(
    compact: bool,
    ocr_column: impl IntoElement + 'static,
    details_column: impl IntoElement + 'static,
) -> AnyElement {
    if compact {
        view()
            .flex_col()
            .gap(px(6.0))
            .w_full()
            .min_w(px(0.0))
            .child(ocr_column)
            .child(
                view()
                    .w_full()
                    .h(px(1.0))
                    .flex_shrink_0()
                    .bg(move || theme().border),
            )
            .child(details_column)
            .into_element()
    } else {
        view()
            .flex_row()
            .items_start()
            .gap(px(10.0))
            .w_full()
            .min_w(px(0.0))
            .child(ocr_column)
            .child(
                view()
                    .w(px(1.0))
                    .self_stretch()
                    .flex_shrink_0()
                    .bg(move || theme().border),
            )
            .child(details_column)
            .into_element()
    }
}

fn stage_region_overlay(
    stage: StageView,
    details: Option<selection::RunDetails>,
    hover_region: Signal<Option<StageFocus>>,
    focus_region: Signal<Option<StageFocus>>,
    panel_focused: Signal<bool>,
    canvas_area: Signal<(f32, f32)>,
) -> AnyElement {
    let rects = region_rects(&stage.regions);
    let Some(index) = active_region_index(hover_region, focus_region, &stage.run_id, &rects) else {
        return view().into_element();
    };
    let (available_w, available_h) = canvas_area.get();
    let panel_w = (available_w - 20.0).clamp(220.0, 860.0);
    let panel_max_h = (available_h - 20.0).max(48.0);
    // A hover-driven panel must not take the pointer from the region that
    // shows it. When the keyboard opened it, it is a real target: its text
    // can be selected and its scroll region reached with Tab.
    let interactive = focus_region
        .get()
        .is_some_and(|focus| focus.run_id.as_str() == stage.run_id);
    view()
        .absolute()
        .inset_0()
        .p(px(10.0))
        .flex_row()
        .items_center()
        .justify_center()
        .pointer_events(if interactive {
            PointerEvents::Auto
        } else {
            PointerEvents::None
        })
        .child(stage_region_panel(
            &stage,
            index,
            details.as_ref(),
            panel_w,
            panel_max_h,
            interactive,
            panel_focused,
        ))
        .into_element()
}

struct StageSignals {
    lightbox: Signal<Option<StageImage>>,
    hover_region: Signal<Option<StageFocus>>,
    focus_region: Signal<Option<StageFocus>>,
    panel_focused: Signal<bool>,
    canvas_area: Signal<(f32, f32)>,
    stage_ref: ElementRef,
}

struct StageMeta {
    status: String,
    tone: Tone,
    run_id: String,
    when: String,
    range: Option<String>,
}

impl StageMeta {
    fn chips(&self) -> Vec<AnyElement> {
        let mut chips: Vec<AnyElement> =
            vec![chip(truncate(&self.run_id, 22)), chip(self.when.clone())];
        if let Some(range) = &self.range {
            chips.push(chip(range.clone()));
        }
        chips
    }

    fn row(&self, extra: Vec<AnyElement>) -> AnyElement {
        view()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .flex_wrap()
            .child(tag(&self.status, self.tone))
            .children(self.chips())
            .children(extra)
            .into_element()
    }

    fn detail_row(&self, extra: Vec<AnyElement>) -> AnyElement {
        view()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .flex_wrap()
            .children(self.chips())
            .children(extra)
            .into_element()
    }
}

fn stage_status_screen(meta: AnyElement, content: impl IntoElement + 'static) -> AnyElement {
    view()
        .flex_col()
        .flex_1()
        .gap(px(8.0))
        .child(meta)
        .child(content)
        .into_element()
}

fn stage_body(
    state: AppState,
    lightbox: Signal<Option<StageImage>>,
    hover_region: Signal<Option<StageFocus>>,
    focus_region: Signal<Option<StageFocus>>,
    panel_focused: Signal<bool>,
    canvas_area: Signal<(f32, f32)>,
    stage_ref: ElementRef,
) -> AnyElement {
    let snapshot_resource = state.snapshot;
    snapshot_resource.with(move |value| {
        let Some(snapshot) = value.and_then(|inner| inner.as_ref()) else {
            return empty_state(
                "No snapshot yet",
                "Waiting for the daemon snapshot or local event log.",
            )
            .into_element();
        };
    let anchor = state.effective.get();
    if anchor
        .time_ms
        .and_then(|time_ms| selection::block_for_time(&snapshot.activity, time_ms))
        .is_none()
    {
        return empty_state(
            "No activity block selected",
            "The selected time is outside the rolling 24-hour window.",
        )
        .into_element();
    }
    let Some(run_id) = anchor.run_id else {
        return view()
            .flex_col()
            .flex_1()
            .gap(px(8.0))
            .child(empty_state(
                "No capture run in this block",
                "Select a block with capture activity to view its screenshot.",
            ))
            .into_element();
    };
    let Some(event) = find_capture_run(&snapshot.events, &run_id) else {
        return view()
            .flex_col()
            .flex_1()
            .gap(px(8.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .flex_wrap()
                    .child(tag("Run unavailable", Tone::Warning))
                    .child(chip(truncate(&run_id, 22))),
            )
            .child(empty_state(
                "Capture run not found",
                "The selected run is no longer in the event log tail.",
            ))
            .into_element();
    };
    let payload = event_payload(event);
    let status = payload
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let range = anchor
        .time_ms
        .and_then(|time_ms| selection::block_for_time(&snapshot.activity, time_ms))
        .map(activity::block_range);
    let meta = StageMeta {
        status: status.to_string(),
        tone: event_tone("capture_run", payload),
        run_id,
        when: local_time(event_time(event)),
        range,
    };
    let signals = StageSignals {
        lightbox,
        hover_region,
        focus_region,
        panel_focused,
        canvas_area,
        stage_ref,
    };

    let media = match stage_media_for_run(state.run_media, &meta) {
        Ok(media) => media,
        Err(screen) => return *screen,
    };

    let details = selection::run_details(&snapshot.events, &meta.run_id);
    let Some(stage_view) = build_stage(&media, details.as_ref()) else {
        return stage_status_screen(
            meta.row(Vec::new()),
            empty_state(
                "No retained image",
                "This run has no stored frame or changed regions. Crops expire after their retention window.",
            ),
        );
    };
    stage_ready_content(stage_view, details, &meta, &signals)
    })
}

fn stage_status_err(meta: AnyElement, content: impl IntoElement + 'static) -> Box<AnyElement> {
    Box::new(stage_status_screen(meta, content))
}

fn stage_media_for_run(
    media: Resource<RunMedia, String>,
    meta: &StageMeta,
) -> Result<RunMedia, Box<AnyElement>> {
    let matched = media.get().filter(|item| item.run_id == meta.run_id);
    let Some(media) = matched else {
        if media.loading() {
            return Err(stage_status_err(
                meta.row(Vec::new()),
                empty_state(
                    "Loading screenshot…",
                    "Reading the retained image files for this run.",
                ),
            ));
        }
        if let Some(error) = media.error() {
            return Err(stage_status_err(
                meta.row(Vec::new()),
                view()
                    .child(empty_state(
                        "Media unavailable",
                        "Check the local data directory for retained frames and crops.",
                    ))
                    .child(
                        text(error)
                            .text_size(px(11.0))
                            .text_color(move || theme().muted_foreground),
                    ),
            ));
        }
        return Err(stage_status_err(
            meta.row(Vec::new()),
            empty_state(
                "Loading screenshot…",
                "Reading the retained image files for this run.",
            ),
        ));
    };
    Ok(media)
}

fn stage_ready_content(
    stage_view: StageView,
    details: Option<selection::RunDetails>,
    meta: &StageMeta,
    signals: &StageSignals,
) -> AnyElement {
    let mut extra: Vec<AnyElement> = Vec::new();
    extra.push(chip(format!("{}×{}", stage_view.width, stage_view.height)).into_element());
    extra.push(chip(format!("{} KB", stage_view.bytes / 1024)).into_element());
    if stage_view.frame.is_some() {
        extra.push(chip("Full frame").into_element());
    } else {
        extra.push(chip("Frame not retained").into_element());
    }
    extra.push(
        chip(format!(
            "{} changed region{}",
            stage_view.regions.len(),
            if stage_view.regions.len() == 1 {
                ""
            } else {
                "s"
            }
        ))
        .into_element(),
    );
    if let Some(frame) = &stage_view.frame {
        let shot = frame.clone();
        let lightbox = signals.lightbox;
        extra.push(
            secondary_button("Enlarge full screenshot", move || {
                lightbox.set(Some(shot.clone()));
            })
            .into_element(),
        );
    }

    let show_region_hint = stage_view.frame.is_some() && !stage_view.regions.is_empty();
    let retention_note = stage_view
        .frame
        .is_none()
        .then(|| stage_retention_note(details.as_ref()));
    let mut body = view()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .gap(px(8.0))
        .child(meta.detail_row(extra));
    if let Some(note) = retention_note {
        body = body.child(
            text(note)
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    let panel_details = details;
    let canvas_view = stage_view.clone();
    let overlay_view = stage_view;
    let hover_region = signals.hover_region;
    let focus_region = signals.focus_region;
    let panel_focused = signals.panel_focused;
    let canvas_area = signals.canvas_area;
    let stage_ref = signals.stage_ref;
    let mut content = body.child(
        view()
            .element_ref(&stage_ref)
            .test_id("stage-wrapper")
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .w_full()
            .overflow_hidden()
            .on_layout(move |frame: &Bounds<Points>| {
                let next = (frame.size.width.0, frame.size.height.0);
                // A squeezed window can leave no height for the stage. Keep
                // the actual frame so the canvas shrinks instead of painting
                // over the header and activity rows.
                if next.0 > 0.0 && canvas_area.get_untracked() != next {
                    canvas_area.set(next);
                }
            })
            .child(
                view()
                    .absolute()
                    .inset_0()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(dynamic(move || {
                        stage_canvas(canvas_view.clone(), hover_region, focus_region, canvas_area)
                    })),
            )
            .child(dynamic(move || {
                stage_region_overlay(
                    overlay_view.clone(),
                    panel_details.clone(),
                    hover_region,
                    focus_region,
                    panel_focused,
                    canvas_area,
                )
            })),
    );
    if show_region_hint {
        content = content.child(
            text("Hover or focus a changed region to inspect extracted text.")
                .text_size(px(10.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    content.into_element()
}

fn stage_canvas(
    stage: StageView,
    hover_region: Signal<Option<StageFocus>>,
    focus_region: Signal<Option<StageFocus>>,
    canvas_area: Signal<(f32, f32)>,
) -> AnyElement {
    let (available_w, available_h) = canvas_area.get();
    let max_w = (available_w - 8.0).max(80.0);
    let max_h = (available_h - 8.0).max(60.0);
    let (disp_w, disp_h) = fit_dims(stage.width, stage.height, max_w, max_h);
    let run_key: SharedString = stage.run_id.clone().into();
    let backdrop = stage_backdrop(
        &stage,
        &run_key,
        (disp_w, disp_h),
        hover_region,
        focus_region,
    );
    let scrim = stage_scrim(
        &run_key,
        hover_region,
        focus_region,
        region_rects(&stage.regions),
    );
    let mut canvas = view()
        .relative()
        .w(px(disp_w))
        .h(px(disp_h))
        .overflow_hidden()
        .rounded(move || theme().radius)
        .border(px(1.0))
        .border_color(move || theme().border)
        .bg(move || theme().muted.opacity(0.35))
        .test_id("stage-canvas")
        .child(backdrop)
        .child(scrim);

    for (index, region) in stage.regions.iter().enumerate() {
        canvas = canvas.child(stage_region_block(
            &stage,
            region,
            index,
            (disp_w, disp_h),
            &run_key,
            hover_region,
            focus_region,
        ));
    }
    canvas.into_element()
}

fn region_display_rect(
    region: &StageRegion,
    stage: &StageView,
    disp: (f32, f32),
) -> (f32, f32, f32, f32) {
    let (disp_w, disp_h) = disp;
    let sx = (region.region.x as f32 / stage.width as f32 * disp_w).clamp(0.0, disp_w);
    let sy = (region.region.y as f32 / stage.height as f32 * disp_h).clamp(0.0, disp_h);
    let sw = (region.region.width as f32 / stage.width as f32 * disp_w)
        .max(14.0)
        .min((disp_w - sx).max(1.0));
    let sh = (region.region.height as f32 / stage.height as f32 * disp_h)
        .max(14.0)
        .min((disp_h - sy).max(1.0));
    (sx, sy, sw, sh)
}

fn stage_backdrop(
    stage: &StageView,
    run_key: &SharedString,
    disp: (f32, f32),
    hover_region: Signal<Option<StageFocus>>,
    focus_region: Signal<Option<StageFocus>>,
) -> impl IntoElement {
    let regions = region_rects(&stage.regions);
    let background_run = run_key.clone();
    let background_active = move || {
        active_region_index(hover_region, focus_region, &background_run, &regions).is_some()
    };
    let mut backdrop = view().absolute().inset_0().overflow_hidden();
    if let Some(frame) = &stage.frame {
        backdrop = backdrop.child(
            image(ImageSrc::from(frame.path.clone()))
                .absolute()
                .inset_0()
                .w_full()
                .h_full()
                .object_fit(ResizeMode::Contain)
                .test_id("stage-frame-image")
                .label(format!("Full frame for capture run {}", stage.run_id)),
        );
    } else {
        backdrop = backdrop.child(
            view()
                .absolute()
                .inset_0()
                .bg(move || theme().muted.opacity(0.24)),
        );
        for (index, region) in stage.regions.iter().enumerate() {
            let Some(path) = region.crop_path.clone() else {
                continue;
            };
            let (sx, sy, sw, sh) = region_display_rect(region, stage, disp);
            backdrop = backdrop.child(
                image(ImageSrc::from(path))
                    .absolute()
                    .left(px(sx))
                    .top(px(sy))
                    .w(px(sw))
                    .h(px(sh))
                    .object_fit(ResizeMode::Contain)
                    .pointer_events(PointerEvents::None)
                    .test_id(&format!("stage-crop-image-{index}"))
                    .label(format!("Retained crop preview for region {}", index + 1)),
            );
        }
    }
    let backdrop = backdrop.test_id("stage-backdrop").style_with(move |s| {
        if background_active() {
            s.blur(px(7.0))
        } else {
            s.filter_none()
        }
    });
    if reduce_motion() {
        backdrop
    } else {
        backdrop.transition_filter().duration(140.0).ease_out()
    }
}

fn stage_scrim(
    run_key: &SharedString,
    hover_region: Signal<Option<StageFocus>>,
    focus_region: Signal<Option<StageFocus>>,
    regions: Vec<Rect>,
) -> impl IntoElement {
    let scrim_run = run_key.clone();
    let scrim = view()
        .absolute()
        .inset_0()
        .pointer_events(PointerEvents::None)
        .bg(move || theme().color("scrim").unwrap_or(theme().foreground))
        .opacity(move || {
            if active_region_index(hover_region, focus_region, &scrim_run, &regions).is_some() {
                0.32_f32
            } else {
                0.0_f32
            }
        })
        .test_id("stage-scrim");
    if reduce_motion() {
        scrim
    } else {
        scrim.transition_opacity().duration(140.0).ease_out()
    }
}

fn stage_region_label(region: &StageRegion, index: usize, count: usize) -> String {
    let mut label = format!(
        "Changed region {} of {}: {}×{} at {}, {}",
        index + 1,
        count,
        region.region.width,
        region.region.height,
        region.region.x,
        region.region.y
    );
    if !region.ocr.is_empty() {
        label.push_str(", extracted text available");
    }
    label
}

fn stage_region_block(
    stage: &StageView,
    region: &StageRegion,
    index: usize,
    disp: (f32, f32),
    run_key: &SharedString,
    hover_region: Signal<Option<StageFocus>>,
    focus_region: Signal<Option<StageFocus>>,
) -> AnyElement {
    let (sx, sy, sw, sh) = region_display_rect(region, stage, disp);
    let label = stage_region_label(region, index, stage.regions.len());
    let bg_run = run_key.clone();
    let border_width_run = run_key.clone();
    let border_color_run = run_key.clone();
    let hover_enter_focus = StageFocus {
        run_id: run_key.clone(),
        region: region.region.clone(),
    };
    let hover_leave_focus = hover_enter_focus.clone();
    let focus_on_focus = hover_enter_focus.clone();
    let bg_region = region.region.clone();
    let border_width_region = region.region.clone();
    let border_color_region = region.region.clone();
    // A focusable inspector target, not a button: hovering or focusing it
    // reveals the region's text and details. Announcing it as a button would
    // promise an activation that does not exist.
    let block = view()
        .accessible(true)
        .role(AccessibilityRole::Group)
        .label(label)
        .focusable(true)
        .test_id(&format!("stage-region-{index}"))
        .absolute()
        .left(px(sx))
        .top(px(sy))
        .w(px(sw))
        .h(px(sh))
        .p(px(0.0))
        .rounded(px(4.0))
        .border(move || {
            if region_focused(
                hover_region,
                focus_region,
                &border_width_run,
                &border_width_region,
            ) {
                px(2.0)
            } else {
                px(1.0)
            }
        })
        .border_color(move || {
            if region_focused(
                hover_region,
                focus_region,
                &border_color_run,
                &border_color_region,
            ) {
                theme().primary
            } else {
                theme().primary.opacity(0.8)
            }
        })
        .bg(move || {
            if region_focused(hover_region, focus_region, &bg_run, &bg_region) {
                theme().primary.opacity(0.24)
            } else {
                theme().primary.opacity(0.06)
            }
        })
        .focus_visible(|style| {
            style
                .outline(px(2.0))
                .outline_color(move || theme().ring)
                .outline_offset(px(1.0))
        })
        .on_mouse_enter(move |_: &MouseEvent| {
            hover_region.set(Some(hover_enter_focus.clone()));
        })
        .on_mouse_leave(move |_: &MouseEvent| {
            if hover_region.get().as_ref() == Some(&hover_leave_focus) {
                hover_region.set(None);
            }
        })
        .on_focus(move || {
            focus_region.set(Some(focus_on_focus.clone()));
        });
    if reduce_motion() {
        block.into_element()
    } else {
        block
            .transition_colors()
            .duration(120.0)
            .ease_out()
            .into_element()
    }
}

fn history_time_label(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}

fn timeline_history_bar(state: AppState) -> AnyElement {
    let day = state.timeline_day;
    let date_error = state.timeline_date_error;
    let prev = state.clone();
    let next = state.clone();
    let jump_state = state.clone();
    view()
        .flex_col()
        .gap(px(4.0))
        .flex_shrink_0()
        .w_full()
        .min_w(px(0.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .flex_wrap()
                .w_full()
                .min_w(px(0.0))
                .child(icon_button(
                    "Previous day",
                    Icon::ChevronLeft,
                    || true,
                    move || prev.timeline_prev_day(),
                ))
                .child(dynamic(move || {
                    text(format!("History day: {}", day.get()))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .into_element()
                }))
                .child(icon_button(
                    "Next day",
                    Icon::ChevronRight,
                    || true,
                    move || next.timeline_next_day(),
                ))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .flex_1()
                        .min_w(px(170.0))
                        .child(
                            view().flex_1().min_w(px(0.0)).child(
                                field(state.timeline_jump_date, false)
                                    .label("Jump to date")
                                    .placeholder("YYYY-MM-DD"),
                            ),
                        )
                        .child(secondary_button("Go to date", move || {
                            jump_state.jump_timeline_date()
                        })),
                ),
        )
        .child(dynamic(move || match date_error.get() {
            Some(error) => text(error)
                .text_size(px(11.0))
                .text_color(move || theme().destructive)
                .into_element(),
            None => view().into_element(),
        }))
        .into_element()
}

fn capture_history_row(state: &AppState, row: &selection::CaptureListRow) -> AnyElement {
    let select_state = state.clone();
    let run_id = row.run_id.clone();
    let selected = state.effective.get().run_id.as_deref() == Some(row.run_id.as_str());
    let (status_label, tone) = match row.status {
        "captured" => ("Captured", Tone::Success),
        "idle" => ("Idle", Tone::Neutral),
        "skipped" => ("Skipped", Tone::Warning),
        _ => ("Pending", Tone::Warning),
    };
    let when = history_time_label(row.time_ms);
    let regions = format!(
        "{} changed region{}",
        row.regions,
        if row.regions == 1 { "" } else { "s" }
    );
    let app = if row.app_class.is_empty() {
        row.window_title.clone()
    } else if row.window_title.is_empty() {
        row.app_class.clone()
    } else {
        format!("{} · {}", row.app_class, row.window_title)
    };
    let mut chips = view()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .flex_wrap()
        .child(chip(when))
        .child(tag(status_label, tone))
        .child(chip(truncate(&row.run_id, 22)))
        .child(chip(regions));
    if !row.project.is_empty() {
        chips = chips.child(chip(format!("Project {}", truncate(&row.project, 22))));
    }
    let mut body = view()
        .flex_col()
        .items_start()
        .gap(px(4.0))
        .w_full()
        .min_w(px(0.0))
        .child(chips);
    if !app.is_empty() {
        body = body.child(
            text(truncate(&app, 96))
                .text_size(px(11.0))
                .text_color(move || theme().foreground),
        );
    }
    if !row.ocr_excerpt.is_empty() {
        body = body.child(
            text(truncate(&row.ocr_excerpt, 140))
                .text_size(px(10.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    button()
        .on_press(move || select_state.select_run(run_id.clone()))
        .selected(move || selected)
        .selected_style(|style| {
            style
                .bg(move || theme().muted)
                .border_color(move || theme().primary)
        })
        .w_full()
        .p(px(8.0))
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(px(1.0))
        .border_color(move || theme().border)
        .hover(|style| style.bg(move || theme().muted.opacity(0.55)))
        .focus_visible(|style| style.outline(px(2.0)).outline_color(move || theme().ring))
        .child(body)
        .into_element()
}

fn capture_history_body(state: AppState) -> AnyElement {
    dynamic(move || {
        let Some(rows) = timeline_rows(&state) else {
            return empty_state(
                "No snapshot yet",
                "Waiting for the daemon snapshot or local event log.",
            )
            .into_element();
        };
        let total = rows.len();
        if total == 0 {
            return empty_state(
                "No captures match",
                "Adjust the history day, app, project, status, region or OCR filters.",
            )
            .into_element();
        }
        let limit = state.timeline_list_limit.get();
        let shown = total.min(limit);
        let day = state.timeline_day.get();
        let rows = std::rc::Rc::new(rows);
        let rows_count = rows.clone();
        let rows_cells = rows.clone();
        let limit_signal = state.timeline_list_limit;
        let row_state = state.clone();
        let capture_list = list(
            move || rows_count.len().min(limit_signal.get()),
            move |at| {
                let rows = rows_cells.clone();
                let row_state = row_state.clone();
                dynamic(move || {
                    let index = at.index();
                    match rows.get(index) {
                        Some(row) => view()
                            .pb(px(6.0))
                            .child(capture_history_row(&row_state, row))
                            .into_element(),
                        None => view().into_element(),
                    }
                })
            },
        )
        .h(px(240.0))
        .w_full()
        .min_w(px(0.0));
        let mut body = view()
            .flex_col()
            .gap(px(8.0))
            .child(muted(move || {
                format!(
                    "Showing {shown} of {total} capture{} on {day}",
                    if total == 1 { "" } else { "s" }
                )
            }))
            .child(capture_list);
        if total > shown {
            let load_state = state.clone();
            body = body.child(secondary_button("Load more captures", move || {
                load_state.timeline_list_limit.update(|limit| *limit += 10);
            }));
        }
        body.into_element()
    })
}

fn capture_history_section(state: AppState, open: Signal<Vec<SharedString>>) -> AnyElement {
    let content_state = state.clone();
    view()
        .flex_shrink_0()
        .child(disclosure(
            "history",
            "Capture history",
            open,
            view()
                .flex_col()
                .gap(px(8.0))
                .pt(px(10.0))
                .pr(px(4.0))
                .min_w(px(0.0))
                .child(text_field(
                    state.timeline_app_filter,
                    "Filter captures by app class",
                    "App class or title",
                ))
                .child(text_field(
                    state.timeline_project_filter,
                    "Filter captures by project",
                    "Project name",
                ))
                .child(
                    view()
                        .flex_col()
                        .gap(px(6.0))
                        .min_w(px(0.0))
                        .child(tabs_bar(
                            state.timeline_status_filter,
                            "Capture status filter",
                            TIMELINE_STATUS_TABS,
                        ))
                        .child(tabs_bar(
                            state.timeline_region_filter,
                            "Changed region filter",
                            TIMELINE_REGION_TABS,
                        )),
                )
                .child(text_field(
                    state.timeline_ocr_query,
                    "Search capture OCR text",
                    "OCR text search (bounded)",
                ))
                .child(capture_history_body(content_state)),
        ))
        .into_element()
}

fn activity_section(
    state: AppState,
    open: Signal<Vec<SharedString>>,
    compact: Memo<bool>,
) -> AnyElement {
    let blocks = state.clone();
    let runs = state.clone();
    let saved = state.clone();
    let editor = state.clone();
    let events = state;
    view()
        .flex_shrink_0()
        .child(disclosure(
            "activity",
            "Activity",
            open,
            scroll()
                .style_with(move |s| {
                    if compact.get() {
                        s.max_h(px(120.0))
                    } else {
                        s.max_h(px(180.0))
                    }
                })
                .w_full()
                .min_w(px(0.0))
                .child(
                    view()
                        .flex_col()
                        .gap(px(10.0))
                        .pt(px(10.0))
                        .pr(px(4.0))
                        .min_w(px(0.0))
                        .child(dynamic(move || block_summary(blocks.clone())))
                        .child(dynamic(move || selected_run_summary(runs.clone())))
                        .child(dynamic(move || saved_description(saved.clone())))
                        .child(dynamic(move || description_editor(editor.clone())))
                        .child(dynamic(move || block_events(events.clone(), compact))),
                ),
        ))
        .into_element()
}

fn captures_label(count: usize) -> String {
    format!("{count} capture{}", if count == 1 { "" } else { "s" })
}

fn block_summary(state: AppState) -> AnyElement {
    let Some(block) = selected_block(&state) else {
        return empty_state(
            "No block selected",
            "Select a time block on the 24-hour bar to inspect its activity.",
        )
        .into_element();
    };
    let chips: Vec<AnyElement> = vec![
        tag(
            activity::status_label(block.status),
            activity_tone(block.status),
        )
        .into_element(),
        chip(activity::block_range(&block)),
        chip(captures_label(block.captures)),
        chip(format!("{} processed", block.processed)),
        chip(format!("{} pending", block.pending)),
        chip(format!("{} skipped", block.skipped)),
        chip(if block.active {
            "Daemon active"
        } else {
            "Daemon inactive"
        }),
    ];
    subtle_panel(
        view()
            .flex_col()
            .gap(px(6.0))
            .child(section_title("Selected block"))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .flex_wrap()
                    .children(chips),
            )
            .child(
                text(activity::primary_summary(&block))
                    .text_size(px(12.0))
                    .text_color(move || theme().foreground),
            ),
    )
    .into_element()
}

fn selected_run_summary(state: AppState) -> AnyElement {
    let snapshot_resource = state.snapshot;
    snapshot_resource.with(move |value| {
        let Some(snapshot) = value.and_then(|inner| inner.as_ref()) else {
            return empty_state(
                "No snapshot yet",
                "Waiting for the daemon snapshot or local event log.",
            )
            .into_element();
        };
        let anchor = state.effective.get();
        let Some(run_id) = anchor.run_id else {
            return empty_state(
                "No capture run in this block",
                "The selected block has no capture run in the event tail.",
            )
            .into_element();
        };
        let Some(event) = find_capture_run(&snapshot.events, &run_id) else {
            return subtle_panel(
                view()
                    .flex_col()
                    .gap(px(5.0))
                    .child(section_title("Selected run"))
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .flex_wrap()
                            .child(tag("Run unavailable", Tone::Warning))
                            .child(chip(truncate(&run_id, 22))),
                    )
                    .child(
                        text("The selected run is no longer in the event log tail.")
                            .text_size(px(11.0))
                            .text_color(move || theme().muted_foreground),
                    ),
            )
            .into_element();
        };
        let payload = event_payload(event);
        let status = payload
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let summary = summarize_event("capture_run", payload);
        let when = local_time(event_time(event));
        subtle_panel(
            view()
                .flex_col()
                .gap(px(5.0))
                .child(section_title("Selected run"))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .flex_wrap()
                        .child(tag(status, event_tone("capture_run", payload)))
                        .child(chip(truncate(&run_id, 22)))
                        .child(chip(when)),
                )
                .child(text(summary).text_size(px(12.0))),
        )
        .into_element()
    })
}

fn saved_description(state: AppState) -> AnyElement {
    let Some(run_id) = state.effective.get().run_id else {
        return view().into_element();
    };
    let saved = state
        .descriptions
        .get()
        .and_then(|map| map.get(&run_id).cloned());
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
                    .child(section_title("Run description"))
                    .child(
                        view()
                            .flex_row()
                            .gap(px(6.0))
                            .items_center()
                            .flex_wrap()
                            .child(tag("Saved description", Tone::Success))
                            .child(tag(source, Tone::Neutral))
                            .child(
                                text(move || format!("Updated {}", local_time(&updated)))
                                    .text_size(px(11.0))
                                    .text_color(move || theme().muted_foreground),
                            ),
                    )
                    .child(text(desc.description).text_size(px(13.0))),
            )
            .into_element()
        }
        None => subtle_panel(
            view()
                .flex_col()
                .gap(px(5.0))
                .child(section_title("Run description"))
                .child(empty_state(
                    "No saved description for this run",
                    "Write a description below and save it with the run.",
                )),
        )
        .into_element(),
    }
}

fn description_editor(state: AppState) -> AnyElement {
    let stage_run = state.effective.get().run_id;
    let target = state.description_run_id.get().or_else(|| stage_run.clone());
    let Some(target) = target else {
        return subtle_panel(
            view()
                .flex_col()
                .gap(px(5.0))
                .child(section_title("Run description"))
                .child(empty_state(
                    "No capture run selected",
                    "Select a block with a capture run to edit its description.",
                )),
        )
        .into_element();
    };
    // A dirty draft stays with its own run when the stage moves on. Say so,
    // and let Save write to the run the text belongs to.
    let bound_elsewhere = stage_run.as_deref() != Some(target.as_str());
    let label = if bound_elsewhere {
        let short: String = target.chars().take(8).collect();
        format!("Description draft (unsaved for run {short})")
    } else {
        "Description draft".to_string()
    };
    let description = state.run_description;
    let save = state.clone();
    view()
        .flex_col()
        .gap(px(6.0))
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            field(description, true)
                .min_h(px(76.0))
                .test_id("run-description")
                .label("Description draft")
                .placeholder("Describe what changed in this run"),
        )
        .child(primary_button_enabled(
            "Save description",
            move || !description.get().trim().is_empty(),
            move || save.save_run_description(),
        ))
        .child(status_banner(state.save_status))
        .into_element()
}

fn block_events(state: AppState, compact: Memo<bool>) -> AnyElement {
    let anchor = state.effective.get();
    let snapshot_resource = state.snapshot;
    snapshot_resource.with(move |value| {
        let Some(snapshot) = value.and_then(|inner| inner.as_ref()) else {
            return view().into_element();
        };
        let Some(block) = anchor
            .time_ms
            .and_then(|time_ms| selection::block_for_time(&snapshot.activity, time_ms))
            .cloned()
        else {
            return view().into_element();
        };
        let widths: &'static [f32] = if compact.get() {
            &[70.0, 86.0, 0.0]
        } else {
            &[140.0, 130.0, 0.0]
        };
        let events: Vec<&Value> = snapshot
            .events
            .iter()
            .rev()
            .filter(|event| {
                selection::event_time_ms(event)
                    .is_some_and(|time_ms| time_ms >= block.start_ms && time_ms < block.end_ms)
            })
            .take(30)
            .collect();
        let mut body = view()
            .flex_col()
            .gap(px(6.0))
            .child(section_title("Block events"));
        if events.is_empty() {
            return body
                .child(empty_state(
                    "No events in this block",
                    "The selected time has no recorded events in the event tail.",
                ))
                .into_element();
        }
        let rows: Vec<Vec<AnyElement>> = events
            .into_iter()
            .map(|event| {
                let kind = event_kind(event).to_string();
                let payload = event_payload(event).clone();
                let when = local_time_short(event_time(event));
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
        body = body.child(table_shell(&["Time", "Event", "Summary"], widths, rows));
        body.into_element()
    })
}

/// The Timeline page root. The stage flexes above the single activity
/// section, and the time bar stays at the bottom when the content fits.
pub fn timeline(state: AppState) -> impl IntoElement {
    let lightbox = signal(None::<StageImage>);
    let compact = compact_window();
    // Narrow windows start with the secondary activity inspector collapsed
    // so the screenshot stage keeps the available height. It remains one
    // keyboard press away through its header.
    let open = signal(if compact.get_untracked() {
        Vec::new()
    } else {
        vec![SharedString::from("activity")]
    });
    // Height budget for the non-scrolling layout: the stage minimum, the
    // activity section (expanded or collapsed), the gaps, the time bar, and
    // page padding. Below it the stage scrolls while the bar stays pinned.
    let short_window = computed(move || {
        let activity_open = open.get().iter().any(|item| item.as_str() == "activity");
        window().height.0 < if activity_open { 780.0 } else { 680.0 }
    });
    let body_state = state.clone();
    let body =
        dynamic(move || timeline_body(body_state.clone(), lightbox, open, compact, short_window));
    let window_state = state.clone();
    let time_state = state.clone();
    let select_state = state;
    view()
        .w_full()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .gap(px(12.0))
        .child(body)
        .child(view().flex_shrink_0().child(activity::time_bar(
            move || {
                window_state.snapshot.with(|value| {
                    value
                        .and_then(|inner| inner.as_ref())
                        .map(|snapshot| snapshot.activity.clone())
                })
            },
            move || time_state.effective.get().time_ms,
            move |block| select_state.select_block(block),
            compact,
        )))
        .child(screenshot_viewer(lightbox))
}

fn timeline_body(
    state: AppState,
    lightbox: Signal<Option<StageImage>>,
    open: Signal<Vec<SharedString>>,
    compact: Memo<bool>,
    short_window: Memo<bool>,
) -> AnyElement {
    let stage_element = stage(state.clone(), lightbox, compact);
    let activity_element = activity_section(state.clone(), open, compact);
    let history_element = capture_history_section(state, open);
    if short_window.get() {
        // A short window cannot fit the stage, activity, and time bar at
        // once. Keep the time bar pinned and let the stage scroll.
        scroll()
            .test_id("timeline-scroll")
            .flex_1()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .w_full()
            .child(
                view()
                    .flex_col()
                    .gap(px(12.0))
                    .w_full()
                    .min_w(px(0.0))
                    .child(
                        view()
                            .flex_col()
                            .w_full()
                            .min_w(px(0.0))
                            .min_h(px(420.0))
                            .child(stage_element),
                    )
                    .child(activity_element)
                    .child(history_element),
            )
            .into_element()
    } else {
        view()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .w_full()
            .gap(px(12.0))
            .child(stage_element)
            .child(activity_element)
            .child(history_element)
            .into_element()
    }
}

fn screenshot_viewer(lightbox: Signal<Option<StageImage>>) -> impl IntoElement {
    modal_overlay(
        move || lightbox.get().is_some(),
        move || lightbox.set(None),
        "Screenshot viewer",
        move || {
            let Some(shot) = lightbox.get() else {
                return view().into_element();
            };
            let label = format!("Enlarged full screenshot for capture run {}", shot.run_id);
            let meta: Vec<AnyElement> = vec![
                tag("Full frame", Tone::Accent).into_element(),
                chip(format!("{}×{}", shot.width, shot.height)),
                chip(format!("{} KB", shot.bytes / 1024)),
            ];
            view()
                .flex_col()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .flex_wrap()
                        .children(meta),
                )
                .child({
                    let path = shot.path;
                    let shot_width = shot.width;
                    let shot_height = shot.height;
                    image(ImageSrc::from(path))
                        .style_with(move |s| {
                            let max_w = (window().width.0 - 96.0).clamp(160.0, 720.0);
                            let max_h = (window().height.0 - 220.0).clamp(120.0, 440.0);
                            let (width, height) = fit_dims(shot_width, shot_height, max_w, max_h);
                            s.w(px(width)).h(px(height))
                        })
                        .object_fit(ResizeMode::Contain)
                        .rounded(move || theme().radius)
                        .border(px(1.0))
                        .border_color(move || theme().border)
                        .label(label)
                })
                .into_element()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamped_region_rejects_empty_and_out_of_bounds_rects() {
        let (width, height) = (1920, 1080);
        for bad in [
            Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 10,
            },
            Rect {
                x: 0,
                y: 0,
                width: 10,
                height: 0,
            },
            Rect {
                x: 1920,
                y: 0,
                width: 10,
                height: 10,
            },
            Rect {
                x: 0,
                y: 1080,
                width: 10,
                height: 10,
            },
        ] {
            assert_eq!(clamped_region(&bad, width, height), None, "{bad:?}");
        }
        assert_eq!(
            clamped_region(
                &Rect {
                    x: 1900,
                    y: 1000,
                    width: 100,
                    height: 100
                },
                width,
                height
            ),
            Some(Rect {
                x: 1900,
                y: 1000,
                width: 20,
                height: 80
            })
        );
        let inside = Rect {
            x: 10,
            y: 20,
            width: 30,
            height: 40,
        };
        assert_eq!(clamped_region(&inside, width, height), Some(inside));
    }

    #[test]
    fn local_day_bounds_are_half_open_and_contiguous() {
        let (start, end) = local_day_bounds("2026-03-08").unwrap();
        let (next_start, next_end) = local_day_bounds("2026-03-09").unwrap();
        assert!(end > start);
        assert_eq!(end, next_start, "one day ends where the next begins");
        assert!(next_end > next_start);
        assert!(local_day_bounds("not a date").is_none());
    }

    #[test]
    fn retention_notes_name_curated_and_full_frame_originals() {
        let details = |mode: Option<&str>| selection::RunDetails {
            retention_mode: mode.map(str::to_string),
            ..selection::RunDetails::default()
        };
        assert!(stage_retention_note(Some(&details(Some("curated")))).contains("curated original"));
        assert!(
            stage_retention_note(Some(&details(Some("full_frame"))))
                .contains("Full screenshot file is missing")
        );
        assert!(
            stage_retention_note(Some(&details(Some("cropped_diff")))).contains("cropped_diff")
        );
        assert!(stage_retention_note(None).contains("not retained"));
    }
}
