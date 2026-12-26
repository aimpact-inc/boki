//! Mobile Remote shell (`44pt`/`48dp` targets, pairing screen, virtualized thread list & chat,
//! single-shot Ask/Card/ToolGate approval actions, foreground authoritative reconciliation).
//!
//! Security boundary (`ADR-0003` / `ADR-0079`):
//! - Strictly ZERO UI or actions for `AlwaysAllow`, API key/account edits, persona mutation,
//!   MCP configuration, or system settings.
//! - On foreground resume/reconnect (`MobileConnectionState::Reconciling`), every mutating action
//!   button stays `disabled` until authoritative Host state refreshes.

use nsh_base::theme;
use nsh_core::prelude::*;
use nsh_core::time::unix_ms;
use nsh_design::{
    AlertVariant, BadgeVariant, ButtonSize, ButtonVariant, CardSize, CardVariant,
    SeparatorOrientation, toast_error,
};

use crate::corgi::{corgi_indicator, needs_you_reason_slug, thread_status_slug};
use crate::store::{
    BokiStore, MessageAuthor, MobileConnectionState, MobileScreen, PendingApproval, ThreadKind,
    ThreadStatus, boki_store,
};
use crate::ui::{
    MOBILE_TOUCH_MIN_PT, action_button, body_text, caption_text, card_section, divider,
    field_group_input, inline_notice, section_heading, status_chip,
};

/// Mobile remote layout for phones or compact viewports (`< 768pt`).
pub fn mobile_shell() -> impl IntoElement {
    let store = boki_store();
    let actions_ready = computed(move || store.read(|s| s.mobile_connection.actions_enabled()));
    let active_screen = computed(move || store.read(|s| s.mobile_screen));

    view()
        .test_id("mobile-shell")
        .flex_1()
        .bg(move || theme().background)
        .p_safe_area()
        .child(mobile_header(store))
        .child(divider(SeparatorOrientation::Horizontal))
        .child(when(
            move || {
                store.read(|s| matches!(s.mobile_connection, MobileConnectionState::Reconciling))
            },
            move || {
                view().px_3().pt_3().child(inline_notice(
                    "mobile-reconcile-banner",
                    AlertVariant::Warning,
                    "Syncing Host state",
                    "Actions stay disabled until authoritative Host state refreshes.",
                    true,
                ))
            },
        ))
        .child(when(
            move || store.read(|s| matches!(s.mobile_connection, MobileConnectionState::Revoked)),
            move || {
                view().px_3().pt_3().child(inline_notice(
                    "mobile-revoked-banner",
                    AlertVariant::Destructive,
                    "Device revoked",
                    "Desktop revoked this device pairing. Pair again to reconnect.",
                    true,
                ))
            },
        ))
        .child(when(
            move || {
                store.read(|s| matches!(s.mobile_connection, MobileConnectionState::Offline { .. }))
            },
            move || {
                view().px_3().pt_3().child(inline_notice(
                    "mobile-offline-banner",
                    AlertVariant::Warning,
                    "Offline",
                    move || {
                        store.read(|s| match &s.mobile_connection {
                            MobileConnectionState::Offline { reason } => reason.clone(),
                            _ => SharedString::default(),
                        })
                    },
                    true,
                ))
            },
        ))
        .child(view().flex_1().min_h(px(0.0)).child(dynamic(move || {
            let screen = active_screen.get();
            untracked(move || match screen {
                MobileScreen::Pairing => mobile_pairing(store).into_element(),
                MobileScreen::Threads => mobile_threads(store).into_element(),
                MobileScreen::Chat => mobile_chat(store, actions_ready).into_element(),
            })
        })))
        .child(divider(SeparatorOrientation::Horizontal))
        .child(mobile_nav_bar(store))
}

fn mobile_header(store: BokiStore) -> impl IntoElement {
    view()
        .px_3()
        .py_2()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .child(section_heading("Boki Remote", 1))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(status_chip(
                    "mobile-connection-badge",
                    move || store.read(|s| s.mobile_connection.label()),
                    BadgeVariant::Secondary,
                ))
                .child(when(
                    move || {
                        store.read(|s| {
                            s.mobile_route_label.is_some()
                                && s.mobile_connection == MobileConnectionState::Ready
                        })
                    },
                    move || {
                        status_chip(
                            "mobile-route-badge",
                            move || {
                                store.read(|s| s.mobile_route_label.clone().unwrap_or_default())
                            },
                            BadgeVariant::Outline,
                        )
                    },
                ))
                .child(when(
                    move || {
                        store.read(|s| {
                            s.has_saved_mobile_pairing
                                || matches!(s.mobile_connection, MobileConnectionState::Revoked)
                        })
                    },
                    move || {
                        action_button(
                            "mobile-unpair-btn",
                            "Unpair",
                            ButtonVariant::Outline,
                            ButtonSize::Sm,
                            None,
                            false,
                            move || store.unpair_mobile(),
                        )
                    },
                )),
        )
}

fn mobile_nav_bar(store: BokiStore) -> impl IntoElement {
    view()
        .px_3()
        .py_2()
        .flex_row()
        .gap_2()
        .child(view().flex_1().child(action_button(
            "mobile-nav-pairing",
            "Pair",
            ButtonVariant::Outline,
            ButtonSize::Default,
            Some("link-2"),
            false,
            move || store.set_mobile_screen(MobileScreen::Pairing),
        )))
        .child(view().flex_1().child(action_button(
            "mobile-nav-threads",
            "Threads",
            ButtonVariant::Outline,
            ButtonSize::Default,
            Some("list"),
            false,
            move || store.set_mobile_screen(MobileScreen::Threads),
        )))
        .child(view().flex_1().child(action_button(
            "mobile-nav-chat",
            "Chat",
            ButtonVariant::Outline,
            ButtonSize::Default,
            Some("message-square"),
            false,
            move || store.set_mobile_screen(MobileScreen::Chat),
        )))
}

fn mobile_pairing(store: BokiStore) -> impl IntoElement {
    scroll()
        .keyboard_taps(KeyboardTaps::Handled)
        .flex_1()
        .child(
        view()
            .test_id("mobile-pairing-screen")
            .p_4()
            .gap_3()
            .child(card_section(
                "mobile-pairing-card",
                "Pair with Desktop Boki",
                Some("Enter your QR pairing code. Tunnel URL is optional when the QR embeds a Relay or HTTPS URL.".into()),
                CardVariant::Default,
                CardSize::Sm,
                view()
                    .gap_3()
                    .child(field_group_input(
                        "mobile-tunnel-input",
                        "Tunnel URL",
                        "Optional if embedded in QR",
                        None,
                        true,
                        move || Some(store.read(|s| s.mobile_tunnel_url.clone())),
                        false,
                        move |v: &SharedString| store.set_mobile_tunnel_url(v.clone()),
                    ))
                    .child(field_group_input(
                        "mobile-pairing-code-input",
                        "Pairing code",
                        "From desktop QR",
                        None,
                        true,
                        move || Some(store.read(|s| s.mobile_pairing_code.clone())),
                        false,
                        move |v: &SharedString| store.set_mobile_pairing_code(v.clone()),
                    ))
                    .child(action_button(
                        "mobile-pair-connect-btn",
                        "Connect & reconcile",
                        ButtonVariant::Default,
                        ButtonSize::Lg,
                        Some("shield-check"),
                        false,
                        move || {
                            if let Err(err) = store.pair_mobile() {
                                store.set_notice(Some(err.clone()));
                                toast_error(err);
                            }
                        },
                    )),
            ))
            .child(when(
                move || store.read(|s| s.last_notice.is_some()),
                move || {
                    caption_text(move || {
                        store.read(|s| s.last_notice.clone().unwrap_or_default())
                    })
                },
            ))
            .child(caption_text(
                "Mobile Remote never exposes AlwaysAllow, API keys, account edits, or persona settings.",
            )),
    )
}

fn mobile_threads(store: BokiStore) -> impl IntoElement {
    let thread_count = computed(move || store.read(|s| s.threads.len()));

    view()
        .test_id("mobile-threads-screen")
        .flex_1()
        .p_3()
        .gap_2()
        .child(
            list(thread_count, move |at| {
                let row = computed(move || store.read(|s| s.threads.get(at.index()).cloned()));
                view()
                    .min_h(px(MOBILE_TOUCH_MIN_PT + 12.0))
                    .p_3()
                    .rounded(move || theme().radius)
                    .border_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().card)
                    .justify_center()
                    .role(AccessibilityRole::Button)
                    .label(move || {
                        row.with(|r| {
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
                        if let Some(id) = row.with_untracked(|r| r.as_ref().map(|t| t.id.clone())) {
                            store.select_thread(&id);
                            store.set_mobile_screen(MobileScreen::Chat);
                        }
                    })
                    .child(body_text(move || {
                        row.with(|r| r.as_ref().map(|t| t.title.clone()).unwrap_or_default())
                    }))
                    .child(caption_text(move || {
                        row.with(|r| {
                            r.as_ref()
                                .map(|t| {
                                    SharedString::from(format!(
                                        "{} · {}",
                                        t.status.label(),
                                        t.subtitle
                                    ))
                                })
                                .unwrap_or_default()
                        })
                    }))
            })
            .test_id("mobile-thread-list")
            .keyboard_taps(KeyboardTaps::Handled)
            .keys(move || {
                store.read(|s| s.threads.iter().map(|t| t.id.clone()).collect::<Vec<_>>())
            })
            .estimated_item_size(px(64.0))
            .row_gap(px(8.0))
            .flex_1(),
        )
}

fn mobile_chat(store: BokiStore, actions_ready: Memo<bool>) -> impl IntoElement {
    let draft = signal(SharedString::default());
    let active_thread = computed(move || {
        store.read(|s| {
            s.threads
                .iter()
                .find(|t| t.id == s.active_thread_id)
                .cloned()
        })
    });
    let thread_id_prop = computed(move || {
        active_thread.with(|opt| {
            opt.as_ref()
                .map(|t| t.id.clone())
                .unwrap_or_else(|| SharedString::from("none"))
        })
    });
    let is_main_prop = computed(move || {
        active_thread.with(|opt| opt.as_ref().is_some_and(|t| t.kind == ThreadKind::Main))
    });
    let status_prop = computed(move || {
        active_thread.with(|opt| {
            SharedString::from(
                opt.as_ref()
                    .map(|t| thread_status_slug(t.status))
                    .unwrap_or("offline"),
            )
        })
    });
    let reason_prop = computed(move || {
        active_thread.with(|opt| {
            opt.as_ref()
                .and_then(|t| t.needs_you_reason)
                .map(|r| SharedString::from(needs_you_reason_slug(r)))
        })
    });
    let review_seq_prop =
        computed(move || active_thread.with(|opt| opt.as_ref().map_or(0, |t| t.review_seq)));
    let status_text = computed(move || {
        active_thread.with(|opt| match opt {
            Some(t) => SharedString::from(format!("{} · {}", t.title, t.subtitle)),
            None => SharedString::from("No thread"),
        })
    });
    let thread_messages = computed(move || store.read(|s| s.messages.index(&s.active_thread_id)));
    let active_approval =
        computed(move || store.read(|s| s.pending_approvals.get(&s.active_thread_id).cloned()));
    let cancellable_turn = computed(move || {
        active_thread.with(|opt| {
            opt.as_ref().and_then(|t| {
                if matches!(
                    t.status,
                    ThreadStatus::Working | ThreadStatus::Waiting | ThreadStatus::NeedsYou
                ) {
                    t.active_turn_id
                        .as_ref()
                        .map(|tid| (t.id.clone(), tid.0.clone()))
                } else {
                    None
                }
            })
        })
    });

    view()
        .test_id("mobile-chat-screen")
        .flex_1()
        .p_3()
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    corgi_indicator()
                        .thread_id(thread_id_prop)
                        .is_main(is_main_prop)
                        .status(status_prop)
                        .needs_you_reason(reason_prop)
                        .review_seq(review_seq_prop)
                        .status_text(status_text),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(dynamic(move || {
                            let target = cancellable_turn.get();
                            untracked(move || match target {
                                Some((thread_id, turn_id)) => action_button(
                                    "mobile-cancel-turn-btn",
                                    "Cancel",
                                    ButtonVariant::Outline,
                                    ButtonSize::Sm,
                                    None,
                                    move || !actions_ready.get(),
                                    move || {
                                        if actions_ready.get_untracked() {
                                            store.cancel_turn(&thread_id, &turn_id);
                                        }
                                    },
                                )
                                .into_element(),
                                None => view().into_element(),
                            })
                        }))
                        .child(action_button(
                            "mobile-refresh-btn",
                            "Sync",
                            ButtonVariant::Outline,
                            ButtonSize::Sm,
                            Some("refresh-cw"),
                            false,
                            move || store.request_mobile_sync(),
                        )),
                ),
        )
        .child(
            list(
                move || thread_messages.with(|rows| rows.len()),
                move |at| {
                    let msg = computed(move || {
                        thread_messages.with(|list| {
                            let (index, key) = list.get(at.index())?;
                            store.read(|s| {
                                s.messages
                                    .get(*index)
                                    .filter(|m| {
                                        m.key.0 == *key && m.thread_id == s.active_thread_id
                                    })
                                    .cloned()
                            })
                        })
                    });
                    view()
                        .p_3()
                        .rounded(move || theme().radius)
                        .border_1()
                        .border_color(move || theme().border)
                        .bg(move || {
                            msg.with(|m| match m.as_ref().map(|x| x.author) {
                                Some(MessageAuthor::Owner) => {
                                    theme().color("bubble-user").unwrap_or(theme().secondary)
                                }
                                _ => theme().card,
                            })
                        })
                        .gap_1()
                        .child(caption_text(move || {
                            msg.with(|m| match m.as_ref().map(|x| x.author) {
                                Some(MessageAuthor::Owner) => SharedString::from("You"),
                                Some(MessageAuthor::Assistant) => {
                                    store.read(|s| s.speaker(s.active_thread_id.as_ref()))
                                }
                                Some(MessageAuthor::System) => SharedString::from("System"),
                                None => SharedString::default(),
                            })
                        }))
                        .child(body_text(move || {
                            msg.with(|m| m.as_ref().map(|x| x.text.clone()).unwrap_or_default())
                        }))
                },
            )
            .test_id("mobile-message-list")
            .keyboard_taps(KeyboardTaps::Handled)
            .keys(move || {
                thread_messages
                    .with(|list| list.iter().map(|(_, key)| key.clone()).collect::<Vec<_>>())
            })
            .estimated_item_size(px(72.0))
            .row_gap(px(8.0))
            .flex_1(),
        )
        .child(dynamic(move || {
            let approval = active_approval.get();
            untracked(move || match approval {
                Some(item) => mobile_approval_bar(store, item, actions_ready).into_element(),
                None => view().into_element(),
            })
        }))
        .child(
            view()
                .flex_row()
                .items_end()
                .gap_2()
                .pb_keyboard()
                .child(view().flex_1().child(field_group_input(
                    "mobile-composer-input",
                    "Reply",
                    "Send a message",
                    None,
                    false,
                    move || Some(draft.get()),
                    move || !actions_ready.get(),
                    move |v: &SharedString| draft.set(v.clone()),
                )))
                .child(action_button(
                    "mobile-send-btn",
                    "Send",
                    ButtonVariant::Default,
                    ButtonSize::Lg,
                    Some("send"),
                    move || !actions_ready.get() || draft.with(|d| d.trim().is_empty()),
                    move || {
                        let tid = store.read_untracked(|s| s.active_thread_id.clone());
                        let body = draft.get_untracked();
                        if let Err(err) =
                            store.send_owner_message(&tid, &body, unix_ms() as u64, true)
                        {
                            toast_error(err);
                        } else {
                            draft.set(SharedString::default());
                        }
                    },
                )),
        )
}

fn mobile_approval_bar(
    store: BokiStore,
    item: PendingApproval,
    actions_ready: Memo<bool>,
) -> impl IntoElement {
    let tid = store.read_untracked(|s| s.active_thread_id.clone());
    let aid = item.approval_id.clone();

    // Filter out desktop-only choices (`AlwaysAllow`) completely so mobile NEVER renders them.
    let single_shot_choices: Vec<_> = item
        .choices
        .into_iter()
        .filter(|c| !c.desktop_only)
        .collect();

    card_section(
        "mobile-approval-bar",
        format!("{} · {}", item.reason.label(), item.actor),
        Some(item.target),
        CardVariant::Warning,
        CardSize::Sm,
        view()
            .gap_2()
            .child(body_text(format!("Impact: {}", item.impact)))
            .child(
                view()
                    .flex_row()
                    .gap_2()
                    .children(single_shot_choices.into_iter().map(move |choice| {
                        let tid = tid.clone();
                        let aid = aid.clone();
                        let cid = choice.id.clone();
                        let variant = if choice.approve {
                            ButtonVariant::Default
                        } else {
                            ButtonVariant::Destructive
                        };
                        let test_id: &'static str = match choice.id.as_ref() {
                            "approve-once" => "mobile-approve-once",
                            "reject" => "mobile-approve-reject",
                            _ => "mobile-approve-choice",
                        };
                        action_button(
                            test_id,
                            choice.label,
                            variant,
                            ButtonSize::Lg,
                            None,
                            move || {
                                !actions_ready.get()
                                    || store.read(|s| s.approval_in_flight.is_some())
                            },
                            move || {
                                if let Err(err) = store.decide_approval(&tid, &aid, &cid, true) {
                                    toast_error(err);
                                }
                            },
                        )
                    })),
            ),
    )
}
