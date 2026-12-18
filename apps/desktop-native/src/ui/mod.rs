mod activity;
mod components;
mod events;
mod pages;

use nsh_base::theme;
use nsh_core::prelude::*;

use crate::backend::{AppState, Page};
use crate::ui::components::{nav_button, primary_button, secondary_button};

pub fn app_shell(state: AppState) -> impl IntoElement {
    let sidebar = sidebar(state.clone());
    let content = main_content(state);

    view()
        .size_full()
        .min_w(px(720.0))
        .min_h(px(480.0))
        .flex_row()
        .bg(move || theme().background)
        .text_color(move || theme().foreground)
        .child(sidebar)
        .child(content)
}

fn sidebar(state: AppState) -> impl IntoElement {
    let page = state.page;
    let health = state.health;
    let snap = state.snapshot;
    view()
        .w(px(232.0))
        .h_full()
        .flex_col()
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
            let state_nav = state.clone();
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

fn main_content(state: AppState) -> impl IntoElement {
    let page = state.page;
    view()
        .flex_1()
        .h_full()
        .min_w(px(0.0))
        .flex_col()
        .child(top_bar(state.clone()))
        .child(
            scroll().flex_1().child(
                view()
                    .p(px(20.0))
                    .flex_col()
                    .gap(px(16.0))
                    .child(dynamic(move || render_page(state.clone(), page.get()))),
            ),
        )
}

fn top_bar(state: AppState) -> impl IntoElement {
    let page = state.page;
    let snap = state.snapshot;
    let refresh = state.clone();
    let start = state.clone();
    view()
        .h(px(52.0))
        .w_full()
        .px(px(20.0))
        .flex_row()
        .items_center()
        .justify_between()
        .border_b(px(1.0))
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(
            view()
                .flex_col()
                .gap(px(2.0))
                .child(
                    text(move || page.get().label())
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(
                    text(move || match snap.get().flatten() {
                        Some(s) => format!("Last snapshot: {}", s.generated_at),
                        None if snap.loading() => "Loading snapshot...".into(),
                        None => "No snapshot yet".into(),
                    })
                    .text_size(px(10.0))
                    .text_color(move || theme().muted_foreground),
                ),
        )
        .child(
            view()
                .flex_row()
                .gap(px(8.0))
                .items_center()
                .child(
                    text(move || if snap.loading() { "Refreshing..." } else { "" })
                        .text_size(px(11.0))
                        .text_color(move || theme().muted_foreground),
                )
                .child(primary_button("Start daemon", move || start.start_daemon()))
                .child(secondary_button("Refresh", move || refresh.refresh())),
        )
}

fn render_page(state: AppState, page: Page) -> AnyElement {
    match page {
        Page::Dashboard => pages::dashboard(state).into_element(),
        Page::Timeline => pages::timeline(state).into_element(),
        Page::Projects => pages::projects(state).into_element(),
        Page::Summaries => pages::summaries(state).into_element(),
        Page::Chat => pages::chat(state).into_element(),
        Page::Notes => pages::notes(state).into_element(),
        Page::Settings => pages::settings(state).into_element(),
        Page::Privacy => pages::privacy(state).into_element(),
    }
}
