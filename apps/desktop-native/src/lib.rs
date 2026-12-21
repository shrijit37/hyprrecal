#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
#[cfg(feature = "gui")]
use nsh_core::{element::desktop::window as app_window, prelude::*};

pub mod adapters;
#[cfg(feature = "gui")]
mod backend;
pub mod composition;
pub mod daemon;
#[cfg(feature = "gui")]
mod ui;

/// Native module registration (allows TSX embedding / nsh tooling discovery).
#[cfg(feature = "gui")]
#[native_module("hyprrecal/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

/// Application root component.
#[cfg(feature = "gui")]
#[component]
pub fn App() -> impl IntoElement {
    let state = backend::AppState::new();
    app_window()
        .id("main")
        .content(move || ui::app_shell(state.clone()))
}
