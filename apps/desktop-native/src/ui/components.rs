//! The app's `ui` layer: styled controls over `nsh/base`.
//!
//! Features import these, never `nsh/base` directly, so the look stays in
//! one place. Semantic controls (`button`, `switch`, `tabs`, `table` and
//! `progress`) keep their focus and accessibility behavior; only their look
//! (and `field`'s controlled signal binding) lives here.

use std::rc::Rc;

use nsh_base::{
    Input, SelectItem, accordion, accordion_header, accordion_item, accordion_panel,
    accordion_trigger, button, dialog, input, progress, select, switch, tab, table, table_body,
    table_cell, table_head, table_header, table_row, tabs, theme,
};
use nsh_core::{ScrollbarSetting, element::ImageSrc, geometry::Axis, prelude::*};
use serde_json::Value;

use crate::backend::SaveStatus;

/// Semantic color roles for badges, banners and markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Success,
    Warning,
    Danger,
    Accent,
}

impl Tone {
    pub fn dot(self) -> AdaptiveColor {
        match self {
            Tone::Neutral => theme().muted_foreground,
            Tone::Success => theme().primary,
            Tone::Warning => theme().chart_4,
            Tone::Danger => theme().destructive,
            Tone::Accent => theme().primary,
        }
    }

    pub fn text(self) -> AdaptiveColor {
        match self {
            Tone::Neutral => theme().muted_foreground,
            Tone::Success => theme().primary,
            Tone::Warning => theme().card_foreground,
            Tone::Danger => theme().destructive,
            Tone::Accent => theme().primary,
        }
    }

    pub fn surface(self) -> AdaptiveColor {
        match self {
            Tone::Neutral => theme().muted,
            Tone::Success => theme().primary.opacity(0.12),
            Tone::Warning => theme().chart_4.opacity(0.18),
            Tone::Danger => theme().destructive.opacity(0.12),
            Tone::Accent => theme().primary.opacity(0.10),
        }
    }

    pub fn border(self) -> AdaptiveColor {
        match self {
            Tone::Neutral => theme().border,
            Tone::Success => theme().primary.opacity(0.28),
            Tone::Warning => theme().chart_4.opacity(0.45),
            Tone::Danger => theme().destructive.opacity(0.32),
            Tone::Accent => theme().primary.opacity(0.28),
        }
    }

    pub fn fill(self) -> &'static str {
        match self {
            Tone::Danger => "bg-destructive",
            Tone::Warning => "bg-foreground",
            Tone::Neutral => "bg-muted-foreground",
            Tone::Success | Tone::Accent => "bg-primary",
        }
    }
}

/// One icon family for GUI targets. Every glyph is an inline 24-unit Lucide
/// stroke drawing that inherits `currentColor` from the `Icon` wrapper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    Activity,
}

fn icon_markup(name: Icon) -> &'static str {
    match name {
        Icon::ChevronDown => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>"#
        }
        Icon::ChevronLeft => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m15 18-6-6 6-6"/></svg>"#
        }
        Icon::ChevronRight => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg>"#
        }
        Icon::Activity => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M22 12h-4l-3 9L9 3l-3 9H2"/></svg>"#
        }
    }
}

/// An inline SVG icon sized for controls.
pub fn icon(name: Icon) -> AnyElement {
    svg(ImageSrc::svg_markup(icon_markup(name)))
        .w(px(16.0))
        .h(px(16.0))
        .text_color(move || theme().foreground)
        .into_element()
}

/// A small square icon button with an accessible name.
pub fn icon_button(
    label: &'static str,
    name: Icon,
    enabled: impl Fn() -> bool + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .on_press(on_press)
        .disabled(move || !enabled())
        .disabled_style(|s| s.opacity(0.35))
        .accessibility_label(label)
        .w(px(32.0))
        .h(px(32.0))
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .bg(move || theme().secondary)
        .border(px(1.0))
        .border_color(move || theme().border)
        .hover(|s| s.bg(move || theme().muted))
        .active(|s| s.opacity(0.85))
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .child(icon(name))
}

/// One expandable section built on the native `Accordion` behavior: the
/// header is a keyboard button with expanded state, and the panel reveals
/// with a spring (disabled under reduced motion).
pub fn disclosure(
    value: &'static str,
    title: impl Into<SharedString>,
    open: Signal<Vec<SharedString>>,
    body: impl IntoElement + 'static,
) -> impl IntoElement {
    let title: SharedString = title.into();
    let item_value: SharedString = value.into();
    let title_for_text = title.clone();
    let title_for_label = title.clone();
    let panel_label: SharedString = format!("{} details", title).into();
    let value_for_open = item_value.clone();
    let is_open = move || {
        open.get()
            .iter()
            .any(|item| item.as_str() == value_for_open.as_str())
    };
    let chevron = view()
        .items_center()
        .justify_center()
        .rotate(move || if is_open() { deg(180.0) } else { deg(0.0) })
        .child(icon(Icon::ChevronDown));
    let chevron = if reduce_motion() {
        chevron
    } else {
        chevron.transition_transform().duration(180.0).ease_out()
    };
    accordion()
        .value(open)
        .on_change(move |next: &Vec<SharedString>| open.set(next.clone()))
        .child(
            accordion_item()
                .value(item_value)
                .child(
                    accordion_header().level(2).child(
                        accordion_trigger()
                            .accessibility_label(title_for_label)
                            .w_full()
                            .h(px(34.0))
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .rounded(move || theme().radius)
                            .bg(move || theme().muted.opacity(0.4))
                            .hover(|s| s.bg(move || theme().muted.opacity(0.7)))
                            .active(|s| s.bg(move || theme().muted))
                            .focus_visible(|s| {
                                s.outline(px(2.0)).outline_color(move || theme().ring)
                            })
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(icon(Icon::Activity))
                                    .child(
                                        text(title_for_text)
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(move || theme().card_foreground),
                                    ),
                            )
                            .child(chevron),
                    ),
                )
                .child(
                    accordion_panel()
                        .reveal(true)
                        .accessibility_label(panel_label)
                        .child(body),
                ),
        )
}

pub fn panel(body: impl IntoElement) -> impl IntoElement {
    view()
        .flex_col()
        .gap(px(12.0))
        .p(px(16.0))
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(px(1.0))
        .border_color(move || theme().border)
        .child(body)
}

pub fn subtle_panel(body: impl IntoElement) -> impl IntoElement {
    view()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .rounded(move || theme().radius)
        .bg(move || theme().muted.opacity(0.45))
        .border(px(1.0))
        .border_color(move || theme().border)
        .child(body)
}

/// A centered modal over a dimmed backdrop. `open` and the body's signals
/// drive the content; Escape or the Close button dismisses it.
pub fn modal_overlay(
    open: impl Fn() -> bool + 'static,
    on_close: impl Fn() + 'static,
    title: &'static str,
    body: impl Fn() -> AnyElement + 'static,
) -> AnyElement {
    let close = Rc::new(on_close);
    dynamic(move || {
        if !open() {
            return view().into_element();
        }
        let cancel = close.clone();
        let dismiss = close.clone();
        dialog()
            .role(AccessibilityRole::Dialog)
            .label(title)
            .on_cancel(move || (cancel)())
            .child(
                view()
                    .size_full()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .p(px(24.0))
                    .bg(move || {
                        theme()
                            .color("scrim")
                            .unwrap_or(theme().foreground)
                            .opacity(0.55)
                    })
                    .child(
                        view()
                            .flex_col()
                            .gap(px(10.0))
                            .p(px(16.0))
                            .rounded(move || theme().radius)
                            .bg(move || theme().card)
                            .border(px(1.0))
                            .border_color(move || theme().border)
                            .shadow_lg()
                            .max_w(px(920.0))
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(section_title(title))
                                    .child(secondary_button("Close", move || (dismiss)())),
                            )
                            .child(body()),
                    ),
            )
            .into_element()
    })
}

pub fn section_title(title: impl Into<String>) -> impl IntoElement {
    let title = title.into();
    text(title)
        .text_size(px(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().card_foreground)
}

pub fn heading(title: impl Into<String>, subtitle: impl Into<String>) -> impl IntoElement {
    let title = title.into();
    let subtitle = subtitle.into();
    view()
        .flex_col()
        .gap(px(4.0))
        .child(
            text(title)
                .text_size(px(18.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(
            text(subtitle)
                .text_size(px(12.0))
                .text_color(move || theme().muted_foreground),
        )
}

pub fn muted(value: impl Fn() -> String + 'static) -> impl IntoElement {
    text(value)
        .text_size(px(12.0))
        .text_color(move || theme().muted_foreground)
}

pub fn caption(label: impl Into<String>) -> impl IntoElement {
    let label = label.into();
    text(label)
        .text_size(px(10.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().muted_foreground)
}

/// A static label/tone badge with a small status dot.
pub fn tag(label: impl Into<String>, tone: Tone) -> impl IntoElement {
    let label = label.into();
    view()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(999.0))
        .bg(move || tone.surface())
        .border(px(1.0))
        .border_color(move || tone.border())
        .child(
            view()
                .w(px(6.0))
                .h(px(6.0))
                .rounded(px(999.0))
                .bg(move || tone.dot()),
        )
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || tone.text()),
        )
}

/// A reactive badge; the label and tone read live signals.
pub fn tag_dyn(
    label: impl Fn() -> String + 'static,
    tone: impl Fn() -> Tone + Clone + 'static,
) -> impl IntoElement {
    let tone_bg = tone.clone();
    let tone_border = tone.clone();
    let tone_dot = tone.clone();
    let tone_text = tone;
    view()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(999.0))
        .bg(move || tone_bg().surface())
        .border(px(1.0))
        .border_color(move || tone_border().border())
        .child(
            view()
                .w(px(6.0))
                .h(px(6.0))
                .rounded(px(999.0))
                .bg(move || tone_dot().dot()),
        )
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || tone_text().text()),
        )
}

pub fn chip(label: impl Into<SharedString>) -> AnyElement {
    let label = label.into();
    text(label)
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(6.0))
        .border(px(1.0))
        .border_color(move || theme().border)
        .bg(move || theme().muted.opacity(0.5))
        .text_size(px(10.0))
        .text_color(move || theme().muted_foreground)
        .into_element()
}

pub fn info_row(label: impl Into<SharedString>, value: impl IntoElement) -> impl IntoElement {
    let label = label.into();
    view()
        .flex_row()
        .items_start()
        .justify_between()
        .gap(px(12.0))
        .py(px(5.0))
        .child(
            text(label)
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground)
                .flex_shrink_0(),
        )
        .child(
            view()
                .flex_col()
                .items_end()
                .flex_1()
                .min_w(px(0.0))
                .child(value),
        )
}

pub fn stat_tile(
    label: &'static str,
    value: impl Fn() -> String + 'static,
    hint: impl Fn() -> String + 'static,
) -> impl IntoElement {
    view()
        .flex_col()
        .gap(px(4.0))
        .p(px(14.0))
        .flex_1()
        .min_w(px(150.0))
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(px(1.0))
        .border_color(move || theme().border)
        .child(
            text(label)
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .text_size(px(24.0))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().card_foreground),
        )
        .child(
            text(hint)
                .text_size(px(10.0))
                .text_color(move || theme().muted_foreground),
        )
}

pub fn primary_button(label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
    primary_button_enabled(label, || true, on_press)
}

/// A primary button that disables while `enabled` is false.
pub fn primary_button_enabled(
    label: &'static str,
    enabled: impl Fn() -> bool + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .on_press(on_press)
        .disabled(move || !enabled())
        .disabled_style(|s| s.opacity(0.5))
        .h(px(32.0))
        .px(px(12.0))
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .bg(move || theme().primary)
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.85))
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().primary_foreground),
        )
}

pub fn secondary_button(label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
    secondary_button_enabled(label, || true, on_press)
}

/// A secondary button that disables while `enabled` is false.
pub fn secondary_button_enabled(
    label: &'static str,
    enabled: impl Fn() -> bool + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .on_press(on_press)
        .disabled(move || !enabled())
        .disabled_style(|s| s.opacity(0.45))
        .h(px(32.0))
        .px(px(12.0))
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .bg(move || theme().secondary)
        .border(px(1.0))
        .border_color(move || theme().border)
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.85))
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().secondary_foreground),
        )
}

pub fn danger_button(label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
    danger_button_enabled(label, || true, on_press)
}

/// A destructive button that disables while `enabled` is false.
pub fn danger_button_enabled(
    label: &'static str,
    enabled: impl Fn() -> bool + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .on_press(on_press)
        .disabled(move || !enabled())
        .disabled_style(|s| s.opacity(0.45))
        .h(px(32.0))
        .px(px(12.0))
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .bg(move || theme().destructive)
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.85))
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().primary_foreground),
        )
}

pub fn danger_button_dyn(
    label: impl Fn() -> String + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .on_press(on_press)
        .h(px(32.0))
        .px(px(12.0))
        .items_center()
        .justify_center()
        .rounded(move || theme().radius)
        .bg(move || theme().destructive)
        .hover(|s| s.opacity(0.9))
        .active(|s| s.opacity(0.85))
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().primary_foreground),
        )
}

pub fn field(value: Signal<String>, multiline: bool) -> Input {
    input()
        .value(move || value.get())
        .on_change(move |text: &str| value.set(text.to_owned()))
        .multiline(multiline)
        .text_size(px(12.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(move || theme().radius)
        .border(px(1.0))
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .focus(|s| s.border_color(move || theme().ring))
        .w_full()
}

pub fn form_field(
    label: impl Into<SharedString>,
    hint: Option<&'static str>,
    control: impl IntoElement,
) -> impl IntoElement {
    let label = label.into();
    let mut column = view()
        .flex_col()
        .gap(px(4.0))
        .flex_1()
        .min_w(px(190.0))
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        );
    if let Some(hint) = hint {
        column = column.child(
            text(hint)
                .text_size(px(10.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    column.child(control)
}

/// A styled switch backed by the native switch behavior.
pub fn toggle(
    label: impl Into<SharedString>,
    checked: impl Fn() -> bool + Clone + 'static,
    on_change: impl Fn(bool) + 'static,
) -> impl IntoElement {
    let label: SharedString = label.into();
    switch()
        .checked(checked)
        .on_change(move |next: &bool| on_change(*next))
        .accessibility_label(Some(label))
        .track_style(|s| {
            s.w(px(34.0))
                .h(px(20.0))
                .p(px(2.0))
                .rounded(px(999.0))
                .border(px(1.0))
                .items_center()
                .border_color(move || theme().input)
                .bg(move || theme().muted)
                .transition_colors()
                .checked(|s| {
                    s.bg(move || theme().primary)
                        .border_color(move || theme().primary)
                })
        })
        .thumb_style(|s| {
            s.w(px(14.0))
                .h(px(14.0))
                .rounded(px(999.0))
                .bg(move || theme().background)
                .transition_transform()
                .checked(|s| s.translate_x(px(14.0)))
        })
}

pub fn toggle_row(
    label: impl Into<SharedString>,
    hint: Option<&'static str>,
    checked: impl Fn() -> bool + Clone + 'static,
    on_change: impl Fn(bool) + 'static,
) -> impl IntoElement {
    let label = label.into();
    let mut left = view().flex_col().gap(px(2.0)).flex_1().child(
        text(label.clone())
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().foreground),
    );
    if let Some(hint) = hint {
        left = left.child(
            text(hint)
                .text_size(px(10.0))
                .text_color(move || theme().muted_foreground),
        );
    }
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .py(px(6.0))
        .child(left)
        .child(toggle(label, checked, on_change))
}

/// A small linear progress meter (0..100) with semantic color.
pub fn meter(value: impl Fn() -> f32 + 'static, tone: Tone) -> impl IntoElement {
    view().w_full().min_w(px(90.0)).child(
        progress()
            .value(move || value().clamp(0.0, 100.0))
            .track_style(|s| s.h(px(7.0)).w_full().rounded(px(999.0)).overflow_hidden())
            .indicator_style(|s| s.h_full().rounded(px(999.0)))
            .track_class("bg-muted")
            .indicator_class(tone.fill()),
    )
}

/// Segmented enum picker (tabs semantics, class-styled selection).
pub fn segmented(
    options: &'static [(&'static str, &'static str)],
    current: impl Fn() -> String + 'static,
    on_change: impl Fn(String) + 'static,
) -> impl IntoElement {
    let current = Rc::new(current);
    let on_change = Rc::new(on_change);
    let mut row = tabs()
        .flex_row()
        .flex_wrap()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded(move || theme().radius)
        .bg(move || theme().muted)
        .indicator_style(|s| {
            s.top(px(2.0))
                .bottom(px(2.0))
                .rounded(px(7.0))
                .bg(move || theme().card)
                .border(px(1.0))
                .border_color(move || theme().border)
        });
    for (value, label) in options {
        let value = *value;
        let label = *label;
        let selected = {
            let current = current.clone();
            move || current() == value
        };
        let selected_text = selected.clone();
        let on_change = on_change.clone();
        row = row.child(
            tab()
                .selected(selected)
                .on_press(move |_: &()| on_change(value.to_string()))
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .child(
                    text(label)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if selected_text() {
                                theme().foreground
                            } else {
                                theme().muted_foreground
                            }
                        }),
                ),
        );
    }
    // The tab list wraps onto another row when the window is narrow, so
    // every option stays visible and reachable without horizontal scrolling.
    row
}

/// One entry in the shared in-page tab bar. Keys are stable logical slugs;
/// labels may be changed without changing the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabSpec {
    pub key: &'static str,
    pub label: &'static str,
}

/// Shared secondary navigation: a horizontally scrollable tab bar with
/// stable keys, roving keyboard focus, arrow-key navigation (provided by the
/// native `Tabs` behavior), visible focus, and accessible tab names.
pub fn tabs_bar(
    selected: Signal<&'static str>,
    label: &'static str,
    items: &'static [TabSpec],
) -> impl IntoElement {
    let mut row = tabs()
        .orientation(Axis::Horizontal)
        .accessibility_label(SharedString::from(label))
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .p(px(3.0))
        .flex_shrink_0()
        .rounded(move || theme().radius)
        .bg(move || theme().muted.opacity(0.55))
        .border(px(1.0))
        .border_color(move || theme().border)
        .indicator_style(|s| {
            s.top(px(3.0))
                .bottom(px(3.0))
                .rounded(px(7.0))
                .bg(move || theme().card)
                .border(px(1.0))
                .border_color(move || theme().border)
        });
    for item in items {
        let key = item.key;
        let is_selected = move || selected.get() == key;
        let text_selected = is_selected;
        row = row.child(
            tab()
                .selected(is_selected)
                .on_press(move |_: &()| {
                    if selected.get() != key {
                        selected.set(key);
                    }
                })
                .accessibility_label(Some(SharedString::from(item.label)))
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .focus_visible(|s| {
                    s.outline(px(2.0))
                        .outline_color(move || theme().ring)
                        .outline_offset(px(1.0))
                })
                .child(
                    text(item.label)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if text_selected() {
                                theme().foreground
                            } else {
                                theme().muted_foreground
                            }
                        }),
                ),
        );
    }
    scroll()
        .horizontal()
        .scrollbar(ScrollbarSetting::Hidden)
        .w_full()
        .min_w(px(0.0))
        .child(row)
}

/// A single-line text field bound to a page-owned string signal.
pub fn text_field(value: Signal<String>, label: &'static str, placeholder: &'static str) -> Input {
    field(value, false).label(label).placeholder(placeholder)
}

/// A reactive banner for a save/action status. Hidden while there is none.
pub fn status_banner(status: Signal<Option<SaveStatus>>) -> impl IntoElement {
    dynamic(move || match status.get() {
        Some(s) => {
            let tone = if s.ok { Tone::Success } else { Tone::Danger };
            view()
                .w_full()
                .p(px(10.0))
                .rounded(move || theme().radius)
                .bg(move || tone.surface())
                .border(px(1.0))
                .border_color(move || tone.border())
                .child(
                    text(s.message)
                        .text_size(px(12.0))
                        .text_color(move || tone.text()),
                )
                .into_element()
        }
        None => view().into_element(),
    })
}

/// Static read-only table with semantic table parts and a card frame.
pub fn table_shell(
    headers: &'static [&'static str],
    widths: &'static [f32],
    rows: Vec<Vec<AnyElement>>,
) -> AnyElement {
    let mut header = table_row();
    for (index, label) in headers.iter().enumerate() {
        let mut cell = table_head().px(px(12.0)).py(px(8.0)).child(
            text(*label)
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().muted_foreground),
        );
        if widths.get(index).copied().unwrap_or(0.0) > 0.0 {
            cell = cell.w(px(widths[index]));
        } else {
            cell = cell.flex_1();
        }
        header = header.child(cell);
    }
    let mut body = table_body().flex_col();
    if rows.is_empty() {
        body = body.child(
            view().px(px(12.0)).py(px(14.0)).child(
                text("Nothing to show yet.")
                    .text_size(px(12.0))
                    .text_color(move || theme().muted_foreground),
            ),
        );
    }
    for row in rows {
        let mut tr = table_row()
            .items_center()
            .border_t(px(1.0))
            .border_color(move || theme().border);
        for (index, cell) in row.into_iter().enumerate() {
            let mut td = table_cell().px(px(12.0)).py(px(9.0)).items_center();
            if widths.get(index).copied().unwrap_or(0.0) > 0.0 {
                td = td.w(px(widths[index]));
            } else {
                td = td.flex_1().min_w(px(0.0));
            }
            tr = tr.child(td.child(cell));
        }
        body = body.child(tr);
    }
    let min_table_w = widths.iter().filter(|width| **width > 0.0).sum::<f32>() + 150.0;
    view()
        .w_full()
        .min_w(px(0.0))
        .rounded(move || theme().radius)
        .border(px(1.0))
        .border_color(move || theme().border)
        .overflow_hidden()
        .bg(move || theme().card)
        .child(
            scroll().horizontal().w_full().min_w(px(0.0)).child(
                view().w_full().min_w(px(min_table_w)).child(
                    table()
                        .w_full()
                        .flex_col()
                        .child(
                            table_header()
                                .flex_col()
                                .bg(move || theme().muted.opacity(0.55))
                                .child(header),
                        )
                        .child(body),
                ),
            ),
        )
        .into_element()
}

/// A compact top-strip navigation button for narrow windows.
pub fn compact_nav_button(
    label: &'static str,
    selected: impl Fn() -> bool + Clone + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .on_press(on_press)
        .selected(selected.clone())
        .selected_style(|s| s.bg(move || theme().sidebar_accent))
        .flex_shrink_0()
        .flex_row()
        .px(px(9.0))
        .py(px(6.0))
        .items_center()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.6)))
        .active(|s| s.opacity(0.8))
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        theme().sidebar_accent_foreground
                    } else {
                        theme().sidebar_foreground
                    }
                }),
        )
}

pub fn nav_button(
    label: &'static str,
    selected: impl Fn() -> bool + Clone + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .on_press(on_press)
        .selected(selected.clone())
        .selected_style(|s| s.bg(move || theme().sidebar_accent))
        .w_full()
        .flex_row()
        .items_center()
        .justify_start()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.6)))
        .active(|s| s.opacity(0.8))
        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
        .child(
            text(label)
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        theme().sidebar_accent_foreground
                    } else {
                        theme().sidebar_foreground
                    }
                }),
        )
}

/// Read a nested JSON value; missing paths read as `null`.
pub fn json_get<'a>(value: &'a Value, path: &[&str]) -> &'a Value {
    let mut current = value;
    for key in path {
        current = current.get(*key).unwrap_or(&Value::Null);
    }
    current
}

pub fn json_str(value: &Value, path: &[&str]) -> String {
    match json_get(value, path) {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => String::new(),
    }
}

pub fn json_bool(value: &Value, path: &[&str]) -> bool {
    json_get(value, path).as_bool().unwrap_or(false)
}

/// Update a nested key in the config draft, creating missing containers.
pub fn json_set(draft: Signal<Value>, path: &'static [&'static str], next: Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut root = draft.get();
    if !root.is_object() {
        root = Value::Object(Default::default());
    }
    let mut cursor = &mut root;
    for key in parents {
        let Some(object) = cursor.as_object_mut() else {
            return;
        };
        cursor = object
            .entry((*key).to_string())
            .or_insert_with(|| Value::Object(Default::default()));
        if !cursor.is_object() {
            *cursor = Value::Object(Default::default());
        }
    }
    if let Some(object) = cursor.as_object_mut() {
        object.insert((*last).to_string(), next);
    }
    draft.set(root);
}

/// A styled text input bound to a string path in the config draft.
pub fn draft_text(draft: Signal<Value>, path: &'static [&'static str], multiline: bool) -> Input {
    input()
        .value(move || json_str(&draft.get(), path))
        .on_change(move |text: &str| json_set(draft, path, Value::String(text.to_owned())))
        .multiline(multiline)
        .text_size(px(12.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(move || theme().radius)
        .border(px(1.0))
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .focus(|s| s.border_color(move || theme().ring))
        .w_full()
}

/// A numeric input bound to a JSON number path. The field keeps its own text
/// while editing so invalid intermediate input (`"-"`, an empty field) stays
/// visible; the draft value changes only when the input parses. When the
/// draft changes from elsewhere (initial load, reload) the visible text follows
/// it.
pub fn draft_number(draft: Signal<Value>, path: &'static [&'static str], integer: bool) -> Input {
    let text = signal(json_str(&draft.get_untracked(), path));
    let draft_text = computed(move || json_str(&draft.get(), path));
    let own_write = Rc::new(std::cell::RefCell::new(None::<String>));
    let own_effect = own_write.clone();
    effect(move || {
        let next = draft_text.get();
        let mut own = own_effect.borrow_mut();
        if own.as_deref() == Some(next.as_str()) {
            *own = None;
        } else {
            *own = None;
            if text.get_untracked() != next {
                text.set(next);
            }
        }
    });
    input()
        .value(move || text.get())
        .on_change(move |next: &str| {
            text.set(next.to_owned());
            let trimmed = next.trim();
            let parsed = if integer {
                if let Some(rest) = trimmed.strip_prefix('-') {
                    rest.parse::<u64>()
                        .ok()
                        .filter(|n| *n <= i64::MAX as u64 + 1)
                        .map(|n| {
                            if n == i64::MAX as u64 + 1 {
                                Value::from(i64::MIN)
                            } else {
                                Value::from(-(n as i64))
                            }
                        })
                } else {
                    trimmed.parse::<u64>().ok().map(Value::from)
                }
            } else {
                trimmed
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .map(|n| serde_json::Number::from_f64(n as f64).map(Value::Number))
                    .unwrap_or(None)
            };
            if let Some(value) = parsed {
                let changed = json_get(&draft.get(), path) != &value;
                if changed && let Some(number) = value.as_number() {
                    *own_write.borrow_mut() = Some(number.to_string());
                }
                json_set(draft, path, value);
            }
        })
        .multiline(false)
        .text_size(px(12.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(move || theme().radius)
        .border(px(1.0))
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .focus(|s| s.border_color(move || theme().ring))
        .w_full()
}

/// A comma/newline separated list bound to a JSON string-array path.
pub fn draft_list(draft: Signal<Value>, path: &'static [&'static str]) -> Input {
    input()
        .value(move || {
            json_get(&draft.get(), path)
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default()
        })
        .on_change(move |text: &str| {
            let items: Vec<Value> = text
                .split([',', '\n'])
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(|item| Value::String(item.to_string()))
                .collect();
            json_set(draft, path, Value::Array(items));
        })
        .multiline(false)
        .text_size(px(12.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(move || theme().radius)
        .border(px(1.0))
        .border_color(move || theme().input)
        .bg(move || theme().background)
        .focus(|s| s.border_color(move || theme().ring))
        .w_full()
}

/// A toggle row bound to a boolean config path.
pub fn draft_toggle(
    draft: Signal<Value>,
    path: &'static [&'static str],
    label: impl Into<SharedString>,
    hint: Option<&'static str>,
) -> impl IntoElement {
    let checked = move || json_bool(&draft.get(), path);
    toggle_row(label, hint, checked, move |next| {
        json_set(draft, path, Value::Bool(next));
    })
}

/// A styled dropdown select bound to a string value: the app draws the
/// trigger and rows, while focus, typeahead, search, and screen readers come
/// from the native `Select`.
pub fn select_control(
    accessibility_label: &'static str,
    items: impl Fn() -> Vec<SelectItem> + 'static,
    value: impl Fn() -> Option<String> + 'static,
    display: impl Fn() -> String + 'static,
    on_change: impl Fn(String) + 'static,
) -> impl IntoElement {
    let label: SharedString = accessibility_label.into();
    let search_label: SharedString = format!("Search {accessibility_label}").into();
    select()
        .items(items)
        .searchable(true)
        .search_placeholder("Search…")
        .search_accessibility_label(Some(search_label))
        .value(move || value().map(SharedString::from))
        .accessibility_label(Some(label))
        .trigger(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .w_full()
                .min_w(px(180.0))
                .px(px(10.0))
                .py(px(8.0))
                .rounded(move || theme().radius)
                .border(px(1.0))
                .border_color(move || theme().input)
                .bg(move || theme().background)
                .hover(|s| s.bg(move || theme().muted.opacity(0.4)))
                .focus_visible(|s| {
                    s.outline(px(2.0))
                        .outline_color(move || theme().ring)
                        .outline_offset(px(1.0))
                })
                .child(
                    text(display)
                        .text_size(px(12.0))
                        .text_color(move || theme().foreground)
                        .flex_1()
                        .min_w(px(0.0)),
                )
                .child(icon(Icon::ChevronDown)),
        )
        .popup_style(|s| {
            s.p(px(4.0))
                .rounded(move || theme().radius)
                .border(px(1.0))
                .border_color(move || theme().border)
                .bg(move || theme().card)
        })
        .list_style(|s| s.max_h(px(260.0)))
        .item_style(|s| {
            s.px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .text_size(px(12.0))
                .text_color(move || theme().foreground)
        })
        .item_class("focus:bg-muted selected:bg-muted")
        .on_change(move |next: &Option<SharedString>| {
            if let Some(next) = next {
                on_change(next.to_string());
            }
        })
}

/// A segmented option picker bound to a string config path.
pub fn draft_segmented(
    draft: Signal<Value>,
    path: &'static [&'static str],
    label: impl Into<SharedString>,
    hint: Option<&'static str>,
    options: &'static [(&'static str, &'static str)],
) -> impl IntoElement {
    form_field(
        label,
        hint,
        segmented(
            options,
            move || json_str(&draft.get(), path),
            move |next| json_set(draft, path, Value::String(next)),
        ),
    )
}

/// A labelled input bound to a string path.
pub fn draft_field(
    draft: Signal<Value>,
    path: &'static [&'static str],
    label: impl Into<SharedString>,
    hint: Option<&'static str>,
    multiline: bool,
) -> impl IntoElement {
    let label: SharedString = label.into();
    form_field(
        label.clone(),
        hint,
        draft_text(draft, path, multiline).label(label),
    )
}

/// A labelled numeric input bound to a number path.
pub fn draft_number_field(
    draft: Signal<Value>,
    path: &'static [&'static str],
    label: impl Into<SharedString>,
    hint: Option<&'static str>,
    integer: bool,
) -> impl IntoElement {
    let label: SharedString = label.into();
    form_field(
        label.clone(),
        hint,
        draft_number(draft, path, integer).label(label),
    )
}

/// A labelled list input bound to a string-array path.
pub fn draft_list_field(
    draft: Signal<Value>,
    path: &'static [&'static str],
    label: impl Into<SharedString>,
    hint: Option<&'static str>,
) -> impl IntoElement {
    form_field(label, hint, draft_list(draft, path))
}

/// A muted empty-state block with an optional actionable hint.
pub fn empty_state(title: &'static str, hint: &'static str) -> impl IntoElement {
    view()
        .flex_col()
        .gap(px(3.0))
        .p(px(12.0))
        .rounded(move || theme().radius)
        .bg(move || theme().muted.opacity(0.35))
        .child(
            text(title)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            text(hint)
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground),
        )
}

/// Definition row with a right-aligned value and optional caption.
pub fn kv_row(label: &'static str, value: impl Fn() -> String + 'static) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .py(px(4.0))
        .border_b(px(1.0))
        .border_color(move || theme().border.opacity(0.5))
        .child(
            text(label)
                .text_size(px(11.0))
                .text_color(move || theme().muted_foreground)
                .flex_shrink_0(),
        )
        .child(
            view().flex_col().items_end().flex_1().min_w(px(0.0)).child(
                text(value)
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground)
                    .truncate(),
            ),
        )
}
