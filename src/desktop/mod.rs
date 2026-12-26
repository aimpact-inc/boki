//! Boki desktop. The rail, reading pane and inspector follow the desktop-bot-app shell.
#![cfg(not(any(target_os = "ios", target_os = "android")))]
mod chat;
mod groups;
mod inbox;
mod remote;
mod team;
mod workbench;
use crate::store::{BokiStore, DesktopTab, boki_store};
use crate::ui::action_button;
use nsh_core::prelude::*;
use nsh_design::{
    ButtonSize, ButtonVariant, dialog, dialog_body, dialog_description, dialog_footer,
    dialog_header, dialog_title, toast_info,
};

pub fn desktop_shell() -> impl IntoElement {
    let store = boki_store();
    let quick = signal(false);
    on_key("mod+k", move |_| quick.set(!quick.get_untracked()));
    on_key("mod+,", move |_| {
        store.set_desktop_tab(DesktopTab::Accounts)
    });
    on_key("escape", move |_| quick.set(false));
    view()
        .test_id("desktop-shell")
        .flex_1()
        .child(team::shell(store, quick))
        .child(quick_switcher_dialog(store, quick))
}

fn quick_switcher_dialog(store: BokiStore, open: Signal<bool>) -> impl IntoElement {
    dialog()
        .dialog_test_id("desktop-quick-dialog")
        .open(open)
        .on_open_change(move |next: &bool| open.set(*next))
        .dismissible(true)
        .child(
            dialog_header()
                .child(dialog_title().child("Quick switch"))
                .child(
                    dialog_description()
                        .child("Jump to a workbench section with keyboard or click."),
                ),
        )
        .child(
            dialog_body().child(view().gap_2().children(DesktopTab::ALL.iter().copied().map(
                move |tab| {
                    action_button(
                        quick_tab_test_id(tab),
                        tab.label(),
                        ButtonVariant::Outline,
                        ButtonSize::Sm,
                        Some(tab.icon()),
                        false,
                        move || {
                            store.set_desktop_tab(tab);
                            open.set(false);
                            toast_info(format!("Opened {}", tab.label()));
                        },
                    )
                },
            ))),
        )
        .child(dialog_footer().child(action_button(
            "desktop-quick-close",
            "Close",
            ButtonVariant::Ghost,
            ButtonSize::Sm,
            None,
            false,
            move || open.set(false),
        )))
}

fn tab_test_id(tab: DesktopTab) -> &'static str {
    match tab {
        DesktopTab::Chat => "nav-tab-chat",
        DesktopTab::Team => "nav-tab-team",
        DesktopTab::Accounts => "nav-tab-accounts",
        DesktopTab::Providers => "nav-tab-providers",
        DesktopTab::Skills => "nav-tab-skills",
        DesktopTab::Plugins => "nav-tab-plugins",
        DesktopTab::Mcp => "nav-tab-mcp",
        DesktopTab::Remote => "nav-tab-remote",
        DesktopTab::Updates => "nav-tab-updates",
    }
}

fn quick_tab_test_id(tab: DesktopTab) -> &'static str {
    match tab {
        DesktopTab::Chat => "quick-tab-chat",
        DesktopTab::Team => "quick-tab-team",
        DesktopTab::Accounts => "quick-tab-accounts",
        DesktopTab::Providers => "quick-tab-providers",
        DesktopTab::Skills => "quick-tab-skills",
        DesktopTab::Plugins => "quick-tab-plugins",
        DesktopTab::Mcp => "quick-tab-mcp",
        DesktopTab::Remote => "quick-tab-remote",
        DesktopTab::Updates => "quick-tab-updates",
    }
}
