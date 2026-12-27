//! Pure Rust NSH `0.11.0` Boki client (`nsh.json` `"root"` names [`App`]).

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod board;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod bridge;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod connectors;
pub mod corgi;
pub mod desktop;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod desktop_runtime;
#[cfg(target_os = "macos")]
mod keychain;
pub mod mobile;
pub mod remote_client;
pub mod shell;
pub mod store;
pub mod ui;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod updates;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod wechat;

use nsh_base::theme;
use nsh_core::{
    desktop::{QuitMode, QuitRequestOptions, WindowAttributes},
    element::desktop::{
        MenuItem, cancel_quit_request, current_window, on_quit_request, on_reopen, set_quit_mode,
        set_quit_request_options, set_tray, tray, window as app_window,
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
    set_quit_mode(QuitMode::Explicit);
    // In NSH v2 the root is invisible. Only the content's ref can show this window.
    let window = current_window();
    let close = window.clone();
    // AppKit can classify a menu close with no current input event as System.
    // Actual logout and shutdown arrive through the application quit request.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    let voice = stored(None::<desktop::voice::Voice>);
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    provide_context(voice);
    window.on_close_press(move |_| {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        if let Some(active) = voice.get() {
            active.hide();
        }
        close.hide()
    });
    set_quit_request_options(QuitRequestOptions::default().system(true));
    let reopen = window.clone();
    on_reopen(move || reopen.focus());
    on_quit_request(move || {
        if !store.request_quit() {
            cancel_quit_request();
        }
    });

    let tray_state = computed(move || {
        store.read(|s| {
            (
                s.tray_ready,
                s.host_port_count,
                s.pending_approvals.len(),
                s.maintenance_lock.label(),
            )
        })
    });
    effect(move || {
        let (tray_ready, host_port_count, pending_count, lock_label) = tray_state.get();
        let status_line = if !tray_ready {
            crate::ui::locale::l("Host initializing…").to_owned()
        } else if pending_count > 0 {
            crate::ui::locale::local_format!(
                "Remote listeners · {host_port_count} · {pending_count} pending",
                "远程监听 · {host_port_count} · {pending_count} 项待处理",
                "遠程監聽 · {host_port_count} · {pending_count} 項待處理"
            )
        } else {
            crate::ui::locale::local_format!(
                "Remote listeners · {host_port_count}",
                "远程监听 · {host_port_count}",
                "遠程監聽 · {host_port_count}"
            )
        };
        let tooltip = if lock_label == crate::ui::locale::l("Unlocked") {
            format!("Boki · {status_line}")
        } else {
            format!("Boki · {lock_label}")
        };
        let primary = window.clone();
        let chat = window.clone();
        let remote = window.clone();
        let mut tray_item = tray()
            .tooltip(tooltip)
            .on_click(move |_| primary.focus())
            .menu([
                MenuItem::new(status_line).disabled(true),
                MenuItem::separator(),
                MenuItem::new(crate::ui::locale::l("Open Boki")).on_select(move || chat.focus()),
                MenuItem::new(crate::ui::locale::l("Mobile Remote")).on_select(move || {
                    store.set_desktop_tab(DesktopTab::Remote);
                    remote.focus();
                }),
                MenuItem::separator(),
                MenuItem::new(crate::ui::locale::l("Quit Boki")).on_select(move || {
                    store.request_quit();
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
    let mut attributes = WindowAttributes::default();
    if !ui::is_mobile_platform() {
        attributes.close_on_press = Some(false);
    }
    let content = move || {
        if !ui::is_mobile_platform() {
            install_desktop_lifecycle(store);
        }
        view()
            .flex_1()
            .bg(move || theme().background)
            .child(shell::shell())
    };
    app_window()
        .id("main")
        .attributes(attributes)
        .title("Boki")
        .default_size(Size::new(Points(1200.0), Points(780.0)))
        .restore_bounds(true)
        .content(content)
}
