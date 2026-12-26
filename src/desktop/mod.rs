//! Desktop Personal Host workbench shell with sidebar thread list (`virtual_list`), tab
//! navigation, and quick-switcher command dialog (`mod+k`, `Escape`).

mod chat;
mod remote;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod team;
mod workbench;

use nsh_base::{button as base_button, theme};
use nsh_core::prelude::*;
use nsh_design::{
    BadgeVariant, ButtonSize, ButtonVariant, SeparatorOrientation, dialog, dialog_body,
    dialog_description, dialog_footer, dialog_header, dialog_title, icon, toast_info,
};

use crate::store::{BokiStore, DesktopTab, ThreadStatus, boki_store};
use crate::ui::{action_button, caption_text, divider, key_hint, section_heading, status_chip};

/// Desktop workbench layout (`>= 768pt` on desktop targets).
pub fn desktop_shell() -> impl IntoElement {
    let store = boki_store();
    let quick_open = signal(false);
    let active_tab = computed(move || store.read(|s| s.desktop_tab));

    on_key("mod+k", move |_| {
        quick_open.set(!quick_open.get_untracked());
    });
    on_key("escape", move |_| {
        if quick_open.get_untracked() {
            quick_open.set(false);
        }
    });

    view()
        .test_id("desktop-shell")
        .flex_1()
        .flex_row()
        .bg(move || theme().background)
        .child(desktop_sidebar(store, quick_open))
        .child(divider(SeparatorOrientation::Vertical))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .bg(move || theme().background)
                .child(dynamic(move || {
                    let tab = active_tab.get();
                    untracked(move || match tab {
                        DesktopTab::Chat => chat::chat_view(store).into_element(),
                        DesktopTab::Remote => remote::remote_panel(store).into_element(),
                        other => workbench::workbench_view(store, other).into_element(),
                    })
                })),
        )
        .child(quick_switcher_dialog(store, quick_open))
}

fn desktop_sidebar(store: BokiStore, quick_open: Signal<bool>) -> impl IntoElement {
    let thread_count = computed(move || store.read(|s| s.threads.len()));

    view()
        .test_id("desktop-sidebar")
        .w(px(268.0))
        .h_full()
        .bg(move || theme().sidebar)
        .p_3()
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    view()
                        .gap_0p5()
                        .child(section_heading("Boki", 1))
                        .child(caption_text(move || {
                            store.read(|s| {
                                SharedString::from(format!(
                                    "Host · {} TCP ports",
                                    s.host_port_count
                                ))
                            })
                        })),
                )
                .child(status_chip(
                    "desktop-tray-badge",
                    move || {
                        if store.read(|s| s.tray_ready) {
                            SharedString::from("Host ready")
                        } else {
                            SharedString::from("Starting")
                        }
                    },
                    BadgeVariant::Secondary,
                )),
        )
        .child(
            base_button()
                .test_id("desktop-quick-switch-btn")
                .flex_row()
                .items_center()
                .justify_between()
                .h_8()
                .px_2p5()
                .rounded(move || theme().radius)
                .border_1()
                .border_color(move || theme().sidebar_border)
                .bg(move || theme().background)
                .hover(|s| s.bg(move || theme().sidebar_accent))
                .active(|s| s.opacity(0.85))
                .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
                .accessibility_label("Quick switch")
                .on_press(move || quick_open.set(true))
                .child(
                    text("Jump to section")
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                )
                .child(key_hint("Cmd+K")),
        )
        .child(
            view()
                .gap_1()
                .children(DesktopTab::ALL.iter().copied().map(move |tab| {
                    let is_active = computed(move || store.read(|s| s.desktop_tab == tab));
                    base_button()
                        .test_id(tab_test_id(tab))
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .h_8()
                        .px_2p5()
                        .rounded(move || theme().radius)
                        .selected(is_active)
                        .bg(move || {
                            if is_active.get() {
                                theme().sidebar_accent
                            } else {
                                theme().sidebar
                            }
                        })
                        .hover(|s| s.bg(move || theme().sidebar_accent))
                        .active(|s| s.opacity(0.85))
                        .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
                        .accessibility_label(tab.label())
                        .on_press(move || store.set_desktop_tab(tab))
                        .child(icon().name(tab.icon()).size(15.0))
                        .child(
                            text(tab.label())
                                .text_sm()
                                .text_color(move || theme().sidebar_foreground)
                                .flex_1(),
                        )
                })),
        )
        .child(divider(SeparatorOrientation::Horizontal))
        .child(
            text("Threads")
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
        // Virtualized thread list with zero per-cell signals.
        .child(
            list(thread_count, move |at| {
                let row_data = computed(move || store.read(|s| s.threads.get(at.index()).cloned()));
                let active_id = computed(move || store.read(|s| s.active_thread_id.clone()));
                let is_selected = computed(move || {
                    row_data.with(|r| r.as_ref().is_some_and(|t| t.id == active_id.get()))
                });
                base_button()
                    .w_full()
                    .p_2()
                    .rounded(move || theme().radius)
                    .selected(is_selected)
                    .bg(move || {
                        if is_selected.get() {
                            theme().sidebar_accent
                        } else {
                            theme().sidebar
                        }
                    })
                    .hover(|s| s.bg(move || theme().sidebar_accent))
                    .active(|s| s.opacity(0.85))
                    .focus_visible(|s| s.outline(px(2.0)).outline_color(move || theme().ring))
                    .accessibility_label(move || {
                        row_data.with(|r| {
                            r.as_ref()
                                .map(|t| {
                                    SharedString::from(format!(
                                        "{} ({})",
                                        t.title,
                                        t.status.label()
                                    ))
                                })
                                .unwrap_or_default()
                        })
                    })
                    .on_press(move || {
                        if let Some(id) =
                            row_data.with_untracked(|r| r.as_ref().map(|t| t.id.clone()))
                        {
                            store.select_thread(&id);
                            store.set_desktop_tab(DesktopTab::Chat);
                        }
                    })
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap_0p5()
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        text(move || {
                                            row_data.with(|r| {
                                                r.as_ref()
                                                    .map(|t| t.title.clone())
                                                    .unwrap_or_default()
                                            })
                                        })
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || theme().sidebar_foreground)
                                        .number_of_lines(1),
                                    )
                                    .child(
                                        text(move || {
                                            row_data.with(|r| {
                                                r.as_ref()
                                                    .map(|t| {
                                                        SharedString::from(thread_short_state(
                                                            t.status,
                                                        ))
                                                    })
                                                    .unwrap_or_default()
                                            })
                                        })
                                        .text_xs()
                                        .text_color(move || theme().muted_foreground),
                                    ),
                            )
                            .child(
                                text(move || {
                                    row_data.with(|r| {
                                        r.as_ref().map(|t| t.subtitle.clone()).unwrap_or_default()
                                    })
                                })
                                .text_xs()
                                .text_color(move || theme().muted_foreground)
                                .number_of_lines(1),
                            ),
                    )
            })
            .test_id("desktop-thread-list")
            .keys(move || {
                store.read(|s| s.threads.iter().map(|t| t.id.clone()).collect::<Vec<_>>())
            })
            .estimated_item_size(px(56.0))
            .flex_1(),
        )
        .child(action_button(
            "desktop-quit",
            "Quit Boki",
            ButtonVariant::Ghost,
            ButtonSize::Sm,
            None,
            false,
            move || {
                store.request_quit();
            },
        ))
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

const fn thread_short_state(status: ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Idle => "Idle",
        ThreadStatus::Waiting => "Wait",
        ThreadStatus::Working => "Run",
        ThreadStatus::NeedsYou => "Act",
        ThreadStatus::ReadyForReview => "Review",
        ThreadStatus::Resolved => "Done",
        ThreadStatus::Failed => "Err",
        ThreadStatus::Blocked => "Block",
        ThreadStatus::Offline => "Off",
    }
}
