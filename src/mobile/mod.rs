//! The phone: pair with a computer, then its chats and the state of the connection.
//!
//! Security boundary (`ADR-0003` / `ADR-0079`):
//! - Nothing here can grant "always allow", edit keys or accounts, or change connections or
//!   settings of the computer.
//! - While the connection is not `Ready`, every action that changes something is disabled.

use nsh_core::prelude::*;
use nsh_design::toast_error;

use crate::conversation::{ChatIds, Conversation, thread_name};
use crate::corgi::{CORGI_DISPLAY_PT, Scene, corgi_portrait};
use crate::store::{BokiStore, MobileConnectionState, MobileScreen, boki_store};
use crate::ui::{
    ComposerIds, TabItem, caption, confirm, form_field, icon_btn, icon_tile, line_row, notice,
    page_title, primary_btn, quiet_btn, row, row_text, rows, say, service_name, tab_bar,
    text_input_bound, thread_line, tr, ui_font_class, unread_dot,
};

const IDS: ChatIds = ChatIds {
    messages: "mobile-message-list",
    approval: "mobile-approval-bar",
    approve_once: "mobile-approve-once",
    reject: "mobile-approve-reject",
    // Never drawn: a phone drops desktop-only choices.
    always_allow: "mobile-approve-choice",
    choice: "mobile-approve-choice",
    progress: "mobile-todo-progress",
    runtime: "mobile-runtime-chip",
    composer: ComposerIds {
        input: "mobile-composer-input",
        send: "mobile-send-btn",
        stop: "mobile-cancel-turn-btn",
    },
};

/// Phone layout, also shown in a window narrower than `768pt`.
pub fn mobile_shell() -> impl IntoElement {
    let store = boki_store();
    let paired = computed(move || {
        store.read(|s| {
            s.has_saved_mobile_pairing
                || matches!(
                    s.mobile_connection,
                    MobileConnectionState::Reconciling | MobileConnectionState::Ready
                )
        })
    });
    let screen = computed(move || paired.get().then(|| store.read(|s| s.mobile_screen)));

    view()
        .test_id("mobile-shell")
        .app_class(ui_font_class)
        .flex_1()
        .child(dynamic(move || {
            let screen = screen.get();
            untracked(move || match screen {
                None => pair_screen(store).into_element(),
                Some(MobileScreen::Chat) => chat_screen(store).into_element(),
                Some(MobileScreen::Threads) => tabbed(store, threads_screen(store)).into_element(),
                Some(MobileScreen::Pairing) => tabbed(store, computer_screen(store)).into_element(),
            })
        }))
}

/// A screen with the tab bar under it.
fn tabbed(store: BokiStore, body: impl IntoElement) -> impl IntoElement {
    let waiting = computed(move || store.read(|s| s.pending_approvals.len()));
    view()
        .flex_1()
        .child(view().flex_1().pt_safe_area().child(body))
        .child(tab_bar(
            vec![
                TabItem {
                    test_id: "mobile-nav-threads",
                    icon: "message-square",
                    label: "nav.chats",
                    selected: computed(move || {
                        store.read(|s| s.mobile_screen == MobileScreen::Threads)
                    }),
                    badge: Some(waiting),
                },
                TabItem {
                    test_id: "mobile-nav-pairing",
                    icon: "monitor",
                    label: "nav.computer",
                    selected: computed(move || {
                        store.read(|s| s.mobile_screen == MobileScreen::Pairing)
                    }),
                    badge: None,
                },
            ],
            move |at| {
                store.set_mobile_screen(if at == 0 {
                    MobileScreen::Threads
                } else {
                    MobileScreen::Pairing
                })
            },
        ))
}

/// Why nothing can be done right now. Nothing shows while the connection is good.
fn connection_banner(store: BokiStore) -> impl IntoElement {
    let state = computed(move || store.read(|s| s.mobile_connection.clone()));
    dynamic(move || {
        let state = state.get();
        untracked(move || match state {
            MobileConnectionState::Reconciling | MobileConnectionState::Connecting => view()
                .app_class("px-4 pt-3")
                .child(notice(
                    "mobile-reconcile-banner",
                    "refresh-cw",
                    false,
                    move || tr("mobile.syncing"),
                    Scene::Thinking.sticker(40.0),
                ))
                .into_element(),
            MobileConnectionState::Revoked => view()
                .app_class("px-4 pt-3")
                .child(notice(
                    "mobile-revoked-banner",
                    "triangle-alert",
                    true,
                    move || tr("mobile.revoked"),
                    view(),
                ))
                .into_element(),
            MobileConnectionState::Offline { .. } => {
                let saved = store.read(|s| s.has_saved_mobile_pairing);
                view()
                    .app_class("px-4 pt-3")
                    .child(notice(
                        "mobile-offline-banner",
                        "wifi-off",
                        true,
                        move || tr("mobile.offline"),
                        if saved {
                            quiet_btn(
                                "mobile-reconnect-btn",
                                move || tr("mobile.reconnect"),
                                false,
                                move || store.request_mobile_sync(),
                            )
                            .into_element()
                        } else {
                            view().into_element()
                        },
                    ))
                    .into_element()
            }
            MobileConnectionState::Ready | MobileConnectionState::Unpaired => view().into_element(),
        })
    })
}

fn pair_screen(store: BokiStore) -> impl IntoElement {
    let with_address = signal(store.read_untracked(|s| !s.mobile_tunnel_url.is_empty()));
    let trouble = computed(move || store.read(|s| s.last_notice.clone()));
    let welcome =
        computed(move || store.read(|s| s.mobile_connection == MobileConnectionState::Unpaired));
    let revoked =
        computed(move || store.read(|s| s.mobile_connection == MobileConnectionState::Revoked));
    scroll()
        .test_id("mobile-pairing-screen")
        .keyboard_taps(KeyboardTaps::Handled)
        .flex_1()
        .child(
            view().p_safe_area().child(connection_banner(store)).child(
                view()
                    .app_class("w-full max-w-md gap-8 self-center px-6 pt-16 pb-8")
                    .child(
                        view()
                            .app_class("items-center gap-3")
                            .child(dynamic(move || {
                                let side = CORGI_DISPLAY_PT * 1.5;
                                if welcome.get() {
                                    Scene::Welcome.sticker(side).into_element()
                                } else {
                                    corgi_portrait(side).into_element()
                                }
                            }))
                            .child(page_title(move || tr("mobile.pairTitle")))
                            .child(
                                text(move || tr("mobile.pairLead"))
                                    .app_class("text-center text-base text-muted-foreground"),
                            ),
                    )
                    .child(
                        view()
                            .test_id("mobile-pairing-card")
                            .app_class("gap-4")
                            .child(form_field(
                                "mobile.code",
                                text_input_bound(
                                    "mobile-pairing-code-input",
                                    "mobile.code",
                                    "",
                                    move || store.read(|s| s.mobile_pairing_code.clone()),
                                    move |v| store.set_mobile_pairing_code(v.clone()),
                                ),
                            ))
                            .child(when(
                                move || with_address.get(),
                                move || {
                                    form_field(
                                        "mobile.address",
                                        text_input_bound(
                                            "mobile-tunnel-input",
                                            "mobile.address",
                                            "https://",
                                            move || store.read(|s| s.mobile_tunnel_url.clone()),
                                            move |v| store.set_mobile_tunnel_url(v.clone()),
                                        ),
                                    )
                                },
                            ))
                            // A removal is told by the banner; this is for a code that fails.
                            .child(when(
                                move || trouble.with(Option::is_some) && !revoked.get(),
                                move || {
                                    notice(
                                        "mobile-pairing-error",
                                        "triangle-alert",
                                        true,
                                        move || {
                                            trouble
                                                .with(|t| t.as_deref().map(say).unwrap_or_default())
                                        },
                                        view(),
                                    )
                                },
                            ))
                            .child(primary_btn(
                                "mobile-pair-connect-btn",
                                move || tr("mobile.pair"),
                                move || {
                                    store.read(|s| {
                                        s.mobile_pairing_code.trim().is_empty()
                                            || s.mobile_connection
                                                == MobileConnectionState::Connecting
                                    })
                                },
                                move || {
                                    if let Err(err) = store.pair_mobile() {
                                        store.set_notice(Some(err));
                                    }
                                },
                            ))
                            .child(when(
                                move || !with_address.get(),
                                move || {
                                    crate::ui::btn(
                                        "mobile-add-address-btn",
                                        move || tr("mobile.addAddress"),
                                        nsh_design::ButtonVariant::Ghost,
                                        false,
                                        move || with_address.set(true),
                                    )
                                },
                            )),
                    ),
            ),
        )
}

fn threads_screen(store: BokiStore) -> impl IntoElement {
    let count = computed(move || store.read(|s| s.threads.len()));
    view()
        .test_id("mobile-threads-screen")
        .flex_1()
        .child(
            view()
                .app_class("px-5 pt-6 pb-2")
                .child(page_title(move || tr("nav.chats"))),
        )
        .child(connection_banner(store))
        .child(
            list(count, move |at| {
                let thread = computed(move || store.read(|s| s.threads.get(at.index()).cloned()));
                let title = computed(move || {
                    thread.with(|t| {
                        t.as_ref()
                            .map(|t| store.read(|s| thread_name(s, t)))
                            .unwrap_or_default()
                    })
                });
                let line = thread_line(thread, title, computed(|| false));
                view().app_class("px-2").child(line_row(
                    "mobile-thread-row",
                    line,
                    true,
                    view(),
                    unread_dot(line.unread),
                    move || {
                        if let Some(id) =
                            thread.with_untracked(|t| t.as_ref().map(|t| t.id.clone()))
                        {
                            store.select_thread(&id);
                            store.set_mobile_screen(MobileScreen::Chat);
                        }
                    },
                ))
            })
            .test_id("mobile-thread-list")
            .keys(move || {
                store.read(|s| s.threads.iter().map(|t| t.id.clone()).collect::<Vec<_>>())
            })
            .estimated_item_size(px(64.0))
            .empty(when(
                move || store.read(|s| s.mobile_connection == MobileConnectionState::Ready),
                || crate::ui::surface::resting_empty("mobile.empty", view()),
            ))
            .content_padding_y(px(8.0))
            .flex_1(),
        )
}

fn computer_screen(store: BokiStore) -> impl IntoElement {
    let ready = computed(move || store.read(|s| s.mobile_connection.actions_enabled()));
    scroll().test_id("mobile-computer-screen").flex_1().child(
        view()
            .app_class("w-full max-w-xl gap-6 self-center px-5 pt-6 pb-8")
            .child(page_title(move || tr("nav.computer")))
            .child(
                rows().child(
                    row()
                        .child(icon_tile("monitor"))
                        .child(
                            view()
                                .test_id("mobile-connection-badge")
                                .app_class("min-w-0 flex-1 flex-row")
                                .child(row_text(
                                    move || tr("mobile.yourComputer"),
                                    move || {
                                        tr(store.read(|s| match s.mobile_connection {
                                            MobileConnectionState::Unpaired => "mobile.unpaired",
                                            MobileConnectionState::Connecting => {
                                                "mobile.connecting"
                                            }
                                            MobileConnectionState::Reconciling => "mobile.syncing",
                                            MobileConnectionState::Ready => "mobile.connected",
                                            MobileConnectionState::Offline { .. } => {
                                                "mobile.offline"
                                            }
                                            MobileConnectionState::Revoked => "mobile.revoked",
                                        }))
                                    },
                                )),
                        )
                        .child(when(
                            move || ready.get() && store.read(|s| s.mobile_route_label.is_some()),
                            move || {
                                view().test_id("mobile-route-badge").child(caption(move || {
                                    store.read(|s| {
                                        s.mobile_route_label
                                            .as_deref()
                                            .map(route_name)
                                            .unwrap_or_default()
                                    })
                                }))
                            },
                        ))
                        .child(quiet_btn(
                            "mobile-refresh-btn",
                            move || {
                                tr(if ready.get() {
                                    "mobile.refresh"
                                } else {
                                    "mobile.reconnect"
                                })
                            },
                            move || {
                                store.read(|s| {
                                    s.mobile_connection == MobileConnectionState::Reconciling
                                })
                            },
                            move || store.request_mobile_sync(),
                        )),
                ),
            )
            .child(quiet_btn(
                "mobile-unpair-btn",
                move || tr("mobile.unpair"),
                false,
                move || {
                    confirm(
                        tr("mobile.unpairAsk"),
                        Some(tr("mobile.unpairNote")),
                        tr("mobile.unpair"),
                        move || store.unpair_mobile(),
                    );
                },
            )),
    )
}

/// How the phone got here, in the words the computer's page uses for the same thing.
fn route_name(label: &str) -> SharedString {
    match label {
        "LAN Direct" | "Tailnet" => tr("phones.lan"),
        "Relay" => tr("phones.relay"),
        "Tunnel" => tr("phones.tunnel"),
        other => say(other),
    }
}

fn chat_screen(store: BokiStore) -> impl IntoElement {
    let held = computed(move || store.read(|s| !s.mobile_connection.actions_enabled()));
    let at = computed(move || store.read(|s| s.active_thread_id.clone()));
    let chat = Conversation::new(store, at, IDS, true, held);
    // An approval the computer refused, or anything else said while this is open.
    effect(move || {
        if let Some(message) = store.read(|s| s.last_notice.clone()) {
            untracked(|| {
                toast_error(say(&message));
                store.set_notice(None);
            });
        }
    });
    view()
        .test_id("mobile-chat-screen")
        .flex_1()
        .pt_safe_area()
        .pb_keyboard()
        .child(
            view()
                .app_class("min-h-16 flex-row items-center gap-1 px-2 py-1")
                .child(icon_btn(
                    "mobile-chat-back",
                    "chevron-left",
                    "action.back",
                    false,
                    move || store.set_mobile_screen(MobileScreen::Threads),
                ))
                .child(chat.header()),
        )
        .child(connection_banner(store))
        .child(chat.messages(None))
        .child(
            view()
                .app_class("px-3 pt-2")
                .pb(move || px(safe_area().bottom.0 + 12.0))
                .child(chat.attention())
                .child(
                    chat.composer(
                        view()
                            .test_id(IDS.runtime)
                            .app_class("pl-1.5")
                            .child(caption(move || {
                                store.read(|s| {
                                    s.threads
                                        .iter()
                                        .find(|t| t.id == s.active_thread_id)
                                        .map(|t| service_name(&t.runtime_label))
                                        .unwrap_or_default()
                                })
                            })),
                        view(),
                        || {},
                        |_| {},
                    ),
                ),
        )
}
