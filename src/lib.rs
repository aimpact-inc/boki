//! Pure Rust NSH `0.11.0` Boki client (`nsh.json` `"root"` names [`App`]).

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod bridge;
pub mod corgi;
pub mod desktop;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod desktop_runtime;
pub mod mobile;
pub mod remote_client;
pub mod shell;
pub mod store;
pub mod ui;

use nsh_base::theme;
use nsh_core::{element::desktop::window as app_window, prelude::*};

use crate::store::{BokiState, BokiStore};
use crate::ui::ensure_boki_theme;

/// Native module set referenced by `nsh.json` `"rust": "."`.
#[native_module("boki/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
    registry.assets(corgi::CORGI_ASSETS);
}

fn provide_runtime_store() -> BokiStore {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        if ui::is_mobile_platform() {
            let store = BokiStore::new_with_state(remote_client::initial_mobile_state());
            provide_context(store);
            remote_client::attach_mobile_backend(store);
            store
        } else {
            let store = BokiStore::new_with_state(BokiState::new_desktop_initializing());
            provide_context(store);
            desktop_runtime::attach_desktop_backend(store);
            store
        }
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        let _ = BokiState::default;
        let store = BokiStore::new_with_state(remote_client::initial_mobile_state());
        provide_context(store);
        remote_client::attach_mobile_backend(store);
        store
    }
}

/// Boki root component mounted identically on desktop and mobile surfaces.
#[component]
pub fn App() -> impl IntoElement {
    ensure_boki_theme();
    let _store = provide_runtime_store();

    let content = || {
        view()
            .flex_1()
            .bg(move || theme().background)
            .child(shell::shell())
    };
    app_window().id("main").content(content)
}
