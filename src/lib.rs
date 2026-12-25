//! Pure Rust NSH `0.11.0` Boki client (`nsh.json` `"root"` names [`App`]).

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod bridge;
pub mod corgi;
pub mod desktop;
pub mod mobile;
pub mod shell;
pub mod store;
pub mod ui;

use nsh_base::theme;
use nsh_core::{element::desktop::window as app_window, prelude::*};

use crate::store::provide_boki_store;
use crate::ui::ensure_boki_theme;

/// Native module set referenced by `nsh.json` `"rust": "."`.
#[native_module("boki/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
    registry.assets(corgi::CORGI_ASSETS);
}

/// Boki root component mounted identically on desktop and mobile surfaces.
#[component]
pub fn App() -> impl IntoElement {
    ensure_boki_theme();
    provide_boki_store();

    let content = || {
        view()
            .flex_1()
            .bg(move || theme().background)
            .child(shell::shell())
    };
    app_window().id("main").content(content)
}
