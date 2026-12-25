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
use nsh_core::{
    element::desktop::{
        MenuItem, cancel_quit_request, on_quit_request, quit, set_tray, tray, window as app_window,
    },
    geometry::{Points, Size},
    prelude::*,
};

use crate::store::{BokiState, BokiStore, DesktopTab};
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

fn install_desktop_lifecycle(store: BokiStore) {
    on_quit_request(move || {
        let blocked = store.read_untracked(|s| s.maintenance_lock.blocks_mutations());
        if blocked {
            cancel_quit_request();
            store.set_notice(Some(
                "Native update handover in progress; wait for drain before quitting.".into(),
            ));
        } else {
            quit();
        }
    });

    effect(move || {
        let (tray_ready, host_port_count, pending_count, lock_label) = store.read(|s| {
            (
                s.tray_ready,
                s.host_port_count,
                s.pending_approvals.len(),
                s.maintenance_lock.label(),
            )
        });
        let status_line = if !tray_ready {
            "Host initializing…".to_owned()
        } else if pending_count > 0 {
            format!("In-process Host · {host_port_count} TCP ports · {pending_count} pending")
        } else {
            format!("In-process Host · {host_port_count} TCP ports")
        };
        let tooltip = if lock_label == "Unlocked" {
            format!("Boki · {status_line}")
        } else {
            format!("Boki · {lock_label}")
        };
        let mut tray_item = tray().tooltip(tooltip).menu([
            MenuItem::new(status_line).disabled(true),
            MenuItem::separator(),
            MenuItem::new("Open Boki").on_select(move || {
                store.set_desktop_tab(DesktopTab::Chat);
            }),
            MenuItem::new("Mobile Remote").on_select(move || {
                store.set_desktop_tab(DesktopTab::Remote);
            }),
            MenuItem::separator(),
            MenuItem::new("Quit Boki").on_select(move || {
                let blocked = store.read_untracked(|s| s.maintenance_lock.blocks_mutations());
                if blocked {
                    store.set_notice(Some(
                        "Native update handover in progress; wait for drain before quitting."
                            .into(),
                    ));
                } else {
                    quit();
                }
            }),
        ]);
        if let Some(icon) = corgi::corgi_image_asset(corgi::CorgiState::Idle.static_asset()) {
            tray_item = tray_item.icon(icon);
        }
        set_tray(tray_item);
    });
}

/// Boki root component mounted identically on desktop and mobile surfaces.
#[component]
pub fn App() -> impl IntoElement {
    ensure_boki_theme();
    let store = provide_runtime_store();
    if !ui::is_mobile_platform() {
        install_desktop_lifecycle(store);
    }

    let content = || {
        view()
            .flex_1()
            .bg(move || theme().background)
            .child(shell::shell())
    };
    app_window()
        .id("main")
        .title("Boki")
        .default_size(Size::new(Points(1200.0), Points(780.0)))
        .restore_bounds(true)
        .content(content)
}
