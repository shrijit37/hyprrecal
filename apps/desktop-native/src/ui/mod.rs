mod activity;
mod components;
mod events;
mod pages;
mod timeline;

use nsh_base::theme;
use nsh_core::{ScrollbarSetting, prelude::*};

use crate::backend::{AppState, Page};
use crate::ui::components::{compact_nav_button, nav_button, primary_button, secondary_button};

/// Below this window width the shell moves navigation into a compact top
/// strip, drops secondary status copy, and tightens page padding.
pub(crate) const COMPACT_BREAKPOINT: f32 = 760.0;

pub(crate) fn compact_window() -> Memo<bool> {
    computed(|| window().width.0 < COMPACT_BREAKPOINT)
}

/// Side-by-side panels (Copilot Chat and Notes) need enough width for both
/// a list and a detail pane after the sidebar and page padding are removed.
pub(crate) fn two_column_layout() -> Memo<bool> {
    computed(|| window().width.0 >= 940.0)
}

pub fn app_shell(state: AppState) -> impl IntoElement {
    let compact = compact_window();
    let sidebar = sidebar(state.clone(), compact);
    let content = main_content(state, compact);

    view()
        .size_full()
        .min_w(px(320.0))
        .min_h(px(320.0))
        .flex_row()
        .bg(move || theme().background)
        .text_color(move || theme().foreground)
        .child(sidebar)
        .child(content)
}

fn sidebar(state: AppState, compact: Memo<bool>) -> impl IntoElement {
    let page = state.page;
    let health = state.health;
    let snap = state.snapshot;
    view()
        .test_id("sidebar")
        .w(px(232.0))
        .flex_shrink_0()
        .h_full()
        .flex_col()
        .style_when(compact, |s| s.hidden())
        .border_r(px(1.0))
        .border_color(move || theme().border)
        .bg(move || theme().sidebar)
        .child(
            view()
                .px(px(16.0))
                .py(px(16.0))
                .flex_col()
                .gap(px(4.0))
                .child(
                    text("HyprRecal")
                        .text_size(px(18.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(move || theme().sidebar_foreground),
                )
                .child(
                    text("Local-first · Hyprland · Native")
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child({
            let state_nav = state;
            view()
                .flex_1()
                .flex_col()
                .gap(px(2.0))
                .px(px(8.0))
                .py(px(8.0))
                .children(Page::ALL.into_iter().map(move |p| {
                    let state = state_nav.clone();
                    nav_button(
                        p.label(),
                        move || page.get() == p,
                        move || state.page.set(p),
                    )
                }))
        })
        .child(
            view()
                .px(px(12.0))
                .py(px(12.0))
                .border_t(px(1.0))
                .border_color(move || theme().border)
                .flex_col()
                .gap(px(6.0))
                .child(
                    text(move || match health.get().flatten() {
                        Some(h) if h.daemon_running => format!(
                            "Daemon: running{}",
                            h.pid.map(|p| format!(" (pid {p})")).unwrap_or_default()
                        ),
                        Some(_) => "Daemon: stopped".into(),
                        None if health.loading() => "Daemon: checking...".into(),
                        None => "Daemon: unknown".into(),
                    })
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(move || match snap.get().flatten() {
                        Some(s) => format!("Source: {}", s.source),
                        None => "Source: -".into(),
                    })
                    .text_size(px(11.0))
                    .text_color(move || theme().muted_foreground),
                ),
        )
}

fn compact_header(state: AppState) -> impl IntoElement {
    let page = state.page;
    let nav_state = state;
    view()
        .test_id("compact-header")
        .flex_shrink_0()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b(px(1.0))
        .border_color(move || theme().border)
        .bg(move || theme().sidebar)
        .child(
            text("HyprRecal")
                .text_size(px(14.0))
                .font_weight(FontWeight::BOLD)
                .text_color(move || theme().sidebar_foreground)
                .flex_shrink_0(),
        )
        .child(
            scroll()
                .horizontal()
                .scrollbar(ScrollbarSetting::Hidden)
                .flex_1()
                .min_w(px(0.0))
                .child(view().flex_row().items_center().gap(px(2.0)).children(
                    Page::ALL.into_iter().map(move |p| {
                        let state = nav_state.clone();
                        compact_nav_button(
                            p.label(),
                            move || page.get() == p,
                            move || state.page.set(p),
                        )
                    }),
                )),
        )
}

fn main_content(state: AppState, compact: Memo<bool>) -> impl IntoElement {
    let page = state.page;
    let header_state = state.clone();
    view()
        .test_id("main-content")
        .flex_1()
        .h_full()
        .min_w(px(0.0))
        .flex_col()
        .child(dynamic(move || {
            if compact.get() {
                compact_header(header_state.clone()).into_element()
            } else {
                view().into_element()
            }
        }))
        .child(top_bar(state.clone(), compact))
        .child(dynamic(move || {
            let state = state.clone();
            let page = page.get();
            if page == Page::Timeline {
                // Timeline owns the remaining height: its stage shrinks and
                // its time bar stays at the bottom of the viewport.
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .min_w(px(0.0))
                    .flex_col()
                    .style_with(move |s| {
                        if compact.get() {
                            s.p(px(12.0))
                        } else {
                            s.p(px(20.0))
                        }
                    })
                    .child(timeline::timeline(state))
                    .into_element()
            } else {
                scroll()
                    .flex_1()
                    .min_h(px(0.0))
                    .min_w(px(0.0))
                    .child(
                        view()
                            .flex_col()
                            .gap(px(16.0))
                            .min_w(px(0.0))
                            .style_with(move |s| {
                                if compact.get() {
                                    s.p(px(12.0))
                                } else {
                                    s.p(px(20.0))
                                }
                            })
                            .child(render_page(state, page)),
                    )
                    .into_element()
            }
        }))
}

fn top_bar(state: AppState, compact: Memo<bool>) -> impl IntoElement {
    let page = state.page;
    let snap = state.snapshot;
    let refresh = state.clone();
    let start = state;
    view()
        .test_id("top-bar")
        .min_h(px(52.0))
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .style_with(move |s| {
            if compact.get() {
                s.px(px(12.0)).py(px(8.0))
            } else {
                s.px(px(20.0)).py(px(0.0))
            }
        })
        .border_b(px(1.0))
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(
            view()
                .flex_col()
                .gap(px(2.0))
                .flex_1()
                .min_w(px(96.0))
                .child(
                    text(move || page.get().label())
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate(),
                )
                .child(dynamic(move || {
                    if compact.get() {
                        view().into_element()
                    } else {
                        text(move || match snap.get().flatten() {
                            Some(s) => format!("Last snapshot: {}", s.generated_at),
                            None if snap.loading() => "Loading snapshot...".into(),
                            None => "No snapshot yet".into(),
                        })
                        .text_size(px(10.0))
                        .text_color(move || theme().muted_foreground)
                        .into_element()
                    }
                })),
        )
        .child(
            view()
                .flex_row()
                .gap(px(8.0))
                .items_center()
                .flex_shrink_0()
                .child(dynamic(move || {
                    if compact.get() {
                        view().into_element()
                    } else {
                        text(move || if snap.loading() { "Refreshing..." } else { "" })
                            .text_size(px(11.0))
                            .text_color(move || theme().muted_foreground)
                            .into_element()
                    }
                }))
                .child(primary_button("Start daemon", move || start.start_daemon()))
                .child(secondary_button("Refresh", move || refresh.refresh())),
        )
}

fn render_page(state: AppState, page: Page) -> AnyElement {
    match page {
        Page::Timeline => timeline::timeline(state).into_element(),
        Page::Dashboard => pages::dashboard(state).into_element(),
        Page::Projects => pages::projects(state).into_element(),
        Page::Summaries => pages::summaries(state).into_element(),
        Page::Copilot => pages::copilot(state).into_element(),
        Page::Privacy => pages::privacy(state).into_element(),
        Page::Settings => pages::settings(state).into_element(),
    }
}
