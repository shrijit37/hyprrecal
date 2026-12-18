//! Rolling 24-hour activity bar shown at the top of the Timeline page.
//!
//! Presentation only: the daemon aggregates fixed 10-minute buckets into
//! merged status blocks, and this module maps each block to its semantic
//! activity token, a proportional segment, and a structured hover/focus
//! tooltip. Colors come from the app theme's `activity-*` roles.
//!
//! Motion inventory:
//! - Segment hover/focus: 120 ms color/opacity transition, skipped by the
//!   core under reduced motion; the native focus ring is immediate.
//! - Status tooltip: native `Tooltip` appears after a short pointer rest and
//!   at once on keyboard focus; no custom entrance animation.
//! - Live snapshot refresh: no motion; counts and segments update in place
//!   so five-second polling never draws attention.
//! - Selection, drag, loading/progress, layout changes: none in this bar.

use crate::daemon::activity::{ActivityBlock, ActivityStatus, ActivityWindow};
use nsh_base::{theme, tooltip};
use nsh_core::prelude::*;

use super::components::{info_row, panel, section_title};

const STATUSES: [ActivityStatus; 4] = [
    ActivityStatus::Inactive,
    ActivityStatus::Skipped,
    ActivityStatus::Pending,
    ActivityStatus::Processed,
];

/// One place owns the theme roles for the four activity states.
fn status_color(status: ActivityStatus) -> AdaptiveColor {
    let (token, fallback) = match status {
        ActivityStatus::Inactive => ("activity-inactive", theme().muted_foreground),
        ActivityStatus::Skipped => ("activity-skipped", theme().destructive),
        ActivityStatus::Pending => ("activity-pending", theme().chart_4),
        ActivityStatus::Processed => ("activity-processed", theme().primary),
    };
    theme().color(token).unwrap_or(fallback)
}

fn status_label(status: ActivityStatus) -> &'static str {
    match status {
        ActivityStatus::Inactive => "Inactive",
        ActivityStatus::Skipped => "Skipped",
        ActivityStatus::Pending => "Pending",
        ActivityStatus::Processed => "Processed",
    }
}

fn items(count: usize) -> String {
    format!("{count} item{}", if count == 1 { "" } else { "s" })
}

fn captures(count: usize) -> String {
    format!("{count} capture{}", if count == 1 { "" } else { "s" })
}

fn local_clock(at: i64, with_date: bool) -> String {
    chrono::DateTime::from_timestamp_millis(at)
        .map(|at| {
            let at = at.with_timezone(&chrono::Local);
            if with_date {
                at.format("%b %d %H:%M").to_string()
            } else {
                at.format("%H:%M").to_string()
            }
        })
        .unwrap_or_else(|| "—".into())
}

fn block_range(block: &ActivityBlock) -> String {
    let (Some(start), Some(end)) = (
        chrono::DateTime::from_timestamp_millis(block.start_ms),
        chrono::DateTime::from_timestamp_millis(block.end_ms),
    ) else {
        return "—".into();
    };
    let start_local = start.with_timezone(&chrono::Local);
    let end_local = end.with_timezone(&chrono::Local);
    let crosses_day = start_local.date_naive() != end_local.date_naive();
    format!(
        "{} – {}",
        local_clock(block.start_ms, crosses_day),
        local_clock(block.end_ms, crosses_day)
    )
}

/// The lead statement for a block, matching the tooltip contract for its
/// color role.
fn primary_summary(block: &ActivityBlock) -> String {
    match block.status {
        ActivityStatus::Inactive => {
            if block.active {
                "Daemon active — no data available".into()
            } else {
                "Daemon inactive — no data available".into()
            }
        }
        ActivityStatus::Skipped => format!("{} skipped", items(block.skipped)),
        ActivityStatus::Pending => format!("{} remaining to process", items(block.pending)),
        ActivityStatus::Processed => captures(block.captures),
    }
}

fn block_accessible_label(block: &ActivityBlock) -> String {
    format!(
        "{}: {}, {}",
        status_label(block.status),
        primary_summary(block),
        block_range(block)
    )
}

fn status_badge(status: ActivityStatus) -> AnyElement {
    let color = status_color(status);
    view()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(999.0))
        .bg(move || color.opacity(0.14))
        .border(px(1.0))
        .border_color(move || color.opacity(0.4))
        .child(view().w(px(6.0)).h(px(6.0)).rounded(px(999.0)).bg(color))
        .child(
            text(status_label(status))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
        )
        .into_element()
}

fn tooltip_row(label: &'static str, value: String) -> AnyElement {
    info_row(
        label,
        text(value)
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || theme().popover_foreground),
    )
    .into_element()
}

fn tooltip_bubble(block: &ActivityBlock) -> AnyElement {
    let status = block.status;
    let mut rows: Vec<AnyElement> = Vec::new();
    if status != ActivityStatus::Skipped && block.skipped > 0 {
        rows.push(tooltip_row("Skipped items", items(block.skipped)));
    }
    if status != ActivityStatus::Pending && block.pending > 0 {
        rows.push(tooltip_row("Remaining to process", items(block.pending)));
    }
    if status != ActivityStatus::Processed && block.captures > 0 {
        rows.push(tooltip_row("Captures", captures(block.captures)));
    }

    let mut bubble = view()
        .flex_col()
        .gap(px(4.0))
        .min_w(px(196.0))
        .max_w(px(280.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(move || theme().radius)
        .bg(move || theme().popover)
        .border(px(1.0))
        .border_color(move || theme().border)
        .shadow_md()
        .text_color(move || theme().popover_foreground)
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(status_badge(status))
                .child(
                    text(block_range(block))
                        .text_size(px(10.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(
            text(primary_summary(block))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().popover_foreground),
        );
    if !rows.is_empty() {
        bubble = bubble.child(view().flex_col().children(rows));
    }
    if status == ActivityStatus::Processed {
        bubble = bubble.child(
            text("Captured and fully processed")
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    } else if status == ActivityStatus::Pending {
        bubble = bubble.child(
            text("Captured and waiting for processing")
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    bubble.into_element()
}

fn legend_item(status: ActivityStatus) -> AnyElement {
    let color = status_color(status);
    view()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(view().w(px(8.0)).h(px(8.0)).rounded(px(999.0)).bg(color))
        .child(
            text(status_label(status))
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
        .into_element()
}

fn segment(block: &ActivityBlock, index: usize, grow: f32) -> AnyElement {
    let color = status_color(block.status);
    let label = block_accessible_label(block);
    let bubble = tooltip_bubble(block);
    let segment = view()
        .h_full()
        .w(px(0.0))
        .min_w(px(2.0))
        .flex_grow(grow)
        .flex_shrink_0()
        .bg(color)
        .focusable(true)
        .role(AccessibilityRole::Group)
        .label(label)
        .test_id(&format!("activity-block-{index}"))
        .hover(|style| style.opacity(0.82))
        .focus_visible(|style| {
            style
                .outline(px(2.0))
                .outline_color(move || theme().ring)
                .outline_offset(px(-2.0))
        })
        .tooltip(
            tooltip()
                .delay(150.0)
                .placement(Placement::Top)
                .offset(px(6.0))
                .child(bubble),
        );
    // The core's color transitions skip themselves under reduced motion.
    let segment = if reduce_motion() {
        segment
    } else {
        segment.transition_opacity().duration(120.0).ease_out()
    };
    segment.into_element()
}

/// The activity bar panel for the Timeline page. `None` is the brief state
/// before the first local snapshot loads.
pub fn activity_panel(window: Option<&ActivityWindow>) -> AnyElement {
    let range = window
        .map(|window| {
            format!(
                "{} – {}",
                local_clock(window.window_start_ms, true),
                local_clock(window.window_end_ms, true)
            )
        })
        .unwrap_or_default();

    let summary = match window {
        Some(window) => format!(
            "Last 24 hours activity: {} captures, {} skipped, {} pending",
            window.totals.captures, window.totals.skipped, window.totals.pending
        ),
        None => "Last 24 hours activity loading".into(),
    };

    let mut bar = view()
        .h_full()
        .w_full()
        .flex_row()
        .items_stretch()
        .rounded(move || theme().radius)
        .bg(move || status_color(ActivityStatus::Inactive).opacity(0.35))
        .role(AccessibilityRole::Summary)
        .label(summary);

    let segments: Vec<AnyElement> = match window {
        Some(window) => {
            let total = (window.window_end_ms - window.window_start_ms).max(1) as f32;
            window
                .blocks
                .iter()
                .enumerate()
                .map(|(index, block)| {
                    let duration = (block.end_ms - block.start_ms).max(1) as f32;
                    segment(block, index, duration / total)
                })
                .collect()
        }
        None => vec![
            view()
                .h_full()
                .w(px(0.0))
                .flex_grow(1.0)
                .bg(move || status_color(ActivityStatus::Inactive).opacity(0.55))
                .into_element(),
        ],
    };

    bar = bar.children(segments);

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
                    .flex_wrap()
                    .child(section_title("Last 24 hours"))
                    .child(
                        text(if range.is_empty() {
                            "Waiting for local snapshot".into()
                        } else {
                            range
                        })
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                    ),
            )
            .child(
                text("Colored blocks follow capture status. Hover or focus a block for details.")
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
            )
            .child(
                view()
                    .w_full()
                    .h(px(28.0))
                    .p(px(1.0))
                    .rounded(move || theme().radius)
                    .border(px(1.0))
                    .border_color(move || theme().border)
                    .overflow_hidden()
                    .child(bar),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .flex_wrap()
                    .children(STATUSES.into_iter().map(legend_item)),
            ),
    )
    .into_element()
}
