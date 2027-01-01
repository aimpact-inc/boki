//! Pure Rust NSH `0.12.0` Boki client (`nsh.json` `"root"` names [`App`]).

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod agents;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod attachments;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod board;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod bridge;
#[cfg(target_os = "macos")]
pub mod code;
#[cfg(target_os = "macos")]
pub(crate) mod command;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod connectors;
pub mod conversation;
pub mod corgi;
#[cfg(target_os = "macos")]
pub mod delivery;
pub mod desktop;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod desktop_runtime;
#[cfg(target_os = "macos")]
pub(crate) mod execution;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod git;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod managed;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod messenger;
pub mod mobile;
pub mod quota;
pub mod remote_client;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod rows;
pub mod shell;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod startup_keys;
pub mod store;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod tasks;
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
use crate::ui::{ensure_boki_theme, tr};

/// Native module set referenced by `nsh.json` `"rust": "."`.
#[native_module("boki/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
    registry
        .assets(corgi::CORGI_ASSETS)
        .assets(ui::nav::BOT_ASSETS);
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
            #[cfg(target_os = "macos")]
            if let Some(data) = desktop_runtime::installed_data_dir() {
                if let Some(setup) = code::install::Setup::here() {
                    let (settle, socket) = tasks::CoreSocket::settling();
                    let (feed, code) = code::AccessFeed::open(socket);
                    provide_context(feed);
                    provide_context(code);
                    provide_context(code::install::HcStore::follow(setup, data, code, settle));
                }
            } else if let Some(socket) = code::socket() {
                let (feed, code) = code::AccessFeed::open(socket.into());
                provide_context(feed);
                provide_context(code);
            }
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
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    desktop::notices::install(store);
    let reopen = window.clone();
    on_reopen(move || reopen.focus());
    on_quit_request(move || {
        if !store.request_quit() {
            cancel_quit_request();
        }
    });

    let state = computed(move || {
        store.read(|s| {
            (
                s.tray_ready,
                s.pending_approvals.len(),
                s.maintenance_lock.blocks_mutations(),
                s.host_stopped.is_some(),
            )
        })
    });
    effect(move || {
        let (tray_ready, waiting, updating, stopped) = state.get();
        let status = if updating {
            tr("about.preparing")
        } else if stopped {
            tr("stopped.title")
        } else if !tray_ready {
            tr("host.starting")
        } else if waiting > 0 {
            trf!("tray.waiting", count = waiting)
        } else {
            tr("host.ready")
        };
        let primary = window.clone();
        let chat = window.clone();
        let phones = window.clone();
        let mut tray_item = tray()
            .tooltip(format!("Boki · {status}"))
            .on_click(move |_| primary.focus())
            .menu([
                MenuItem::new(status.to_string()).disabled(true),
                MenuItem::separator(),
                MenuItem::new(tr("tray.open").to_string()).on_select(move || chat.focus()),
                MenuItem::new(tr("nav.remote").to_string()).on_select(move || {
                    store.set_desktop_tab(DesktopTab::Remote);
                    phones.focus();
                }),
                MenuItem::separator(),
                MenuItem::new(tr("tray.quit").to_string()).on_select(move || {
                    store.request_quit();
                }),
            ]);
        if let Some(icon) = corgi::corgi_image_asset("brand/boki/product/tray.png") {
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
    let mut attributes = WindowAttributes::default();
    if !ui::is_mobile_platform() {
        attributes.close_on_press = Some(false);
        attributes.title_bar = Some(ui::window_title_bar());
    } else {
        receive_pairing_links(store);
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
