//! The desktop window: chats in the sidebar, or settings in the same place, and one page beside it.

mod chat;
mod phones;
mod settings;

use nsh_core::prelude::*;
use nsh_design::{
    CommandItem, command_dialog, sidebar, sidebar_content, sidebar_footer, sidebar_group,
    sidebar_group_label, sidebar_header, sidebar_menu,
};

use crate::store::{BokiStore, DesktopTab, RelayUiState, boki_store};
use crate::ui::{
    host_status, icon_btn, nav_row, search_row, thread_row, thread_title, tr, ui_font_class,
};

/// Desktop layout (`>= 768pt`).
pub fn desktop_shell() -> impl IntoElement {
    let store = boki_store();
    let searching = signal(false);
    let tab = computed(move || store.read(|s| s.desktop_tab));
    let in_settings = computed(move || tab.get() != DesktopTab::Chat);

    on_key("mod+k", move |_| {
        searching.set(!searching.get_untracked());
    });
    on_key("mod+,", move |_| {
        store.set_desktop_tab(DesktopTab::Accounts)
    });

    view()
        .test_id("desktop-shell")
        .app_class(ui_font_class)
        .flex_1()
        .flex_row()
        .child(
            view()
                .test_id("desktop-sidebar")
                .app_class("w-64 shrink-0")
                .child(sidebar().child(dynamic(move || {
                    if in_settings.get() {
                        untracked(|| settings_sidebar(store).into_element())
                    } else {
                        untracked(|| chats_sidebar(store, searching).into_element())
                    }
                }))),
        )
        .child(
            view()
                .app_class("min-w-0 flex-1 bg-background")
                .child(dynamic(move || {
                    let tab = tab.get();
                    untracked(move || match tab {
                        DesktopTab::Chat => chat::chat_view(store).into_element(),
                        DesktopTab::Remote => phones::phones_page(store).into_element(),
                        other => settings::settings_page(store, other).into_element(),
                    })
                })),
        )
        .child(search_dialog(store, searching))
}

fn chats_sidebar(store: BokiStore, searching: Signal<bool>) -> impl IntoElement {
    let count = computed(move || store.read(|s| s.threads.len()));
    let ready = computed(move || store.read(|s| s.tray_ready));
    view()
        .flex_1()
        .child(sidebar_header().child(
            sidebar_menu().child(search_row("desktop-quick-switch-btn", move || {
                searching.set(true)
            })),
        ))
        .child(
            view()
                .app_class("px-2")
                .child(sidebar_group_label().text(move || Some(tr("nav.chats")))),
        )
        .child(
            list(count, move |at| {
                let thread = computed(move || store.read(|s| s.threads.get(at.index()).cloned()));
                let selected = computed(move || {
                    thread.with(|t| {
                        t.as_ref()
                            .is_some_and(|t| store.read(|s| s.active_thread_id == t.id))
                    })
                });
                view().app_class("px-2").child(thread_row(
                    "desktop-thread-row",
                    thread,
                    selected,
                    false,
                    move |id| store.select_thread(id),
                ))
            })
            .test_id("desktop-thread-list")
            .keys(move || {
                store.read(|s| s.threads.iter().map(|t| t.id.clone()).collect::<Vec<_>>())
            })
            .estimated_item_size(px(54.0))
            .row_gap(px(2.0))
            .flex_1(),
        )
        .child(
            sidebar_footer().child(
                view()
                    .app_class("flex-row items-center gap-1 pl-2")
                    .child(host_status("desktop-tray-badge", ready, move || {
                        let (ready, reachable) = store.read(|s| {
                            (
                                s.tray_ready,
                                s.host_port_count > 0
                                    || matches!(s.relay_state, RelayUiState::Connected { .. }),
                            )
                        });
                        tr(match (ready, reachable) {
                            (false, _) => "host.starting",
                            (true, true) => "host.phone",
                            (true, false) => "host.ready",
                        })
                    }))
                    .child(icon_btn(
                        "nav-settings",
                        "settings",
                        "nav.settings",
                        false,
                        move || store.set_desktop_tab(DesktopTab::Accounts),
                    )),
            ),
        )
}

/// The settings pages, in the order the sidebar and the search show them.
const PAGES: [(DesktopTab, &str, &str, &str); 7] = [
    (
        DesktopTab::Accounts,
        "nav-tab-accounts",
        "nav.accounts",
        "user-round",
    ),
    (
        DesktopTab::Providers,
        "nav-tab-providers",
        "nav.providers",
        "cpu",
    ),
    (
        DesktopTab::Skills,
        "nav-tab-skills",
        "nav.skills",
        "sparkles",
    ),
    (
        DesktopTab::Plugins,
        "nav-tab-plugins",
        "nav.plugins",
        "blocks",
    ),
    (DesktopTab::Mcp, "nav-tab-mcp", "nav.mcp", "plug"),
    (
        DesktopTab::Remote,
        "nav-tab-remote",
        "nav.remote",
        "smartphone",
    ),
    (
        DesktopTab::Updates,
        "nav-tab-updates",
        "nav.updates",
        "info",
    ),
];

fn settings_sidebar(store: BokiStore) -> impl IntoElement {
    let never = computed(|| false);
    view()
        .flex_1()
        .child(sidebar_header().child(sidebar_menu().child(nav_row(
            "nav-tab-chat",
            "arrow-left",
            "nav.back",
            never,
            move || store.set_desktop_tab(DesktopTab::Chat),
        ))))
        .child(
            sidebar_content().child(
                sidebar_group()
                    .app_class("pt-0")
                    .child(sidebar_group_label().text(move || Some(tr("nav.settings"))))
                    .child(sidebar_menu().children(PAGES.map(
                        move |(tab, test_id, label, icon)| {
                            nav_row(
                                test_id,
                                icon,
                                label,
                                computed(move || store.read(|s| s.desktop_tab == tab)),
                                move || store.set_desktop_tab(tab),
                            )
                        },
                    ))),
            ),
        )
}

/// Chats and settings pages by name.
fn search_dialog(store: BokiStore, open: Signal<bool>) -> impl IntoElement {
    command_dialog()
        .dialog_test_id("desktop-quick-dialog")
        .open(open)
        .on_open_change(move |next: &bool| open.set(*next))
        .placeholder(move || Some(tr("nav.goto")))
        .empty_text(move || Some(tr("nav.noMatch")))
        .accessibility_label(move || Some(tr("nav.search")))
        .items(move || {
            let mut items: Vec<CommandItem> = store.read(|s| {
                s.threads
                    .iter()
                    .map(|t| {
                        CommandItem::new(format!("chat:{}", t.id), thread_title(t))
                            .group(tr("nav.chats"))
                    })
                    .collect()
            });
            items.extend(PAGES.map(|(tab, _, label, _)| {
                CommandItem::new(format!("page:{}", tab.id()), tr(label)).group(tr("nav.settings"))
            }));
            items
        })
        .on_select(move |id: &SharedString| {
            if let Some(thread) = id.strip_prefix("chat:") {
                store.select_thread(thread);
                store.set_desktop_tab(DesktopTab::Chat);
            } else if let Some(page) = id.strip_prefix("page:")
                && let Some((tab, ..)) = PAGES.iter().find(|(tab, ..)| tab.id() == page)
            {
                store.set_desktop_tab(*tab);
            }
        })
}
