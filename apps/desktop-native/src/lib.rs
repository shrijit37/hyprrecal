use nsh_core::{element::desktop::window as app_window, prelude::*};

mod backend;
mod ui;

/// Native module registration (allows TSX embedding / nsh tooling discovery).
#[native_module("hyprrecal/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

/// Application root component.
#[component]
pub fn App() -> impl IntoElement {
    let state = backend::AppState::new();
    app_window()
        .id("main")
        .content(move || ui::app_shell(state.clone()))
}
