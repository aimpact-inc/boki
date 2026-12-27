//! Pure Rust NSH `0.11.0` Boki client (`nsh.json` `"root"` names [`App`]).

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod bridge;
pub mod conversation;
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
use nsh_design::toast_error;

use crate::store::{BokiState, BokiStore, DesktopTab};
use crate::ui::{ensure_boki_theme, tr};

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
            toast_error(tr("tray.updating"));
        } else {
            quit();
        }
    });

    effect(move || {
        let (tray_ready, waiting, updating) = store.read(|s| {
            (
                s.tray_ready,
                s.pending_approvals.len(),
                s.maintenance_lock.blocks_mutations(),
            )
        });
        let status = if updating {
            tr("about.preparing")
        } else if !tray_ready {
            tr("host.starting")
        } else if waiting > 0 {
            trf!("tray.waiting", count = waiting)
        } else {
            tr("host.ready")
        };
        let mut tray_item = tray().tooltip(format!("Boki · {status}")).menu([
            MenuItem::new(status.to_string()).disabled(true),
            MenuItem::separator(),
            MenuItem::new(tr("tray.open").to_string()).on_select(move || {
                store.set_desktop_tab(DesktopTab::Chat);
            }),
            MenuItem::new(tr("nav.remote").to_string()).on_select(move || {
                store.set_desktop_tab(DesktopTab::Remote);
            }),
            MenuItem::separator(),
            MenuItem::new(tr("tray.quit").to_string()).on_select(move || {
                if store.read_untracked(|s| s.maintenance_lock.blocks_mutations()) {
                    toast_error(tr("tray.updating"));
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

/// Takes the pairing code a phone's camera hands over when it reads the code on the computer. It
/// only fills in the form: pairing still takes a press, so a link from anywhere else pairs nothing.
fn receive_pairing_links(store: BokiStore) {
    spawn(async move {
        loop {
            let link = nsh_core::element::next_url_scheme_open().await;
            store.receive_pairing_link(link);
        }
    });
}

/// Boki root component mounted identically on desktop and mobile surfaces.
#[component]
pub fn App() -> impl IntoElement {
    ensure_boki_theme();
    let store = provide_runtime_store();
    if !ui::is_mobile_platform() {
        install_desktop_lifecycle(store);
    } else {
        receive_pairing_links(store);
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
