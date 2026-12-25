//! Desktop thread chat view with Boki Corgi product header, virtualized chat bubbles keyed by
//! [`crate::store::MessageKey`], `Live` step & `todo_progress` summary, `0..=1` head
//! `PendingApproval` bar (with desktop-only `AlwaysAllow`), and composer with `RequestKey` retry.

use nsh_base::theme;
use nsh_core::prelude::*;
use nsh_core::time::unix_ms;
use nsh_design::{
    AlertVariant, BadgeVariant, ButtonSize, ButtonVariant, CardSize, CardVariant,
    SeparatorOrientation, toast_error, toast_info,
};

use crate::corgi::{corgi_indicator, needs_you_reason_slug, thread_status_slug};
use crate::store::{
    BokiStore, MaintenanceLockState, MessageAuthor, PendingApproval, ThreadKind, ThreadStatus,
};
use crate::ui::{
    action_button, body_text, caption_text, card_section, divider, field_group_textarea,
    inline_notice, mono_text, progress_bar, status_chip,
};

/// Active thread chat screen on desktop.
pub fn chat_view(store: BokiStore) -> impl IntoElement {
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
            None => SharedString::from("No thread selected"),
        })
    });
    let thread_messages = computed(move || {
        store.read(|s| {
            s.messages
                .iter()
                .filter(|m| m.thread_id == s.active_thread_id)
                .cloned()
                .collect::<Vec<_>>()
        })
    });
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
    let lock_blocks = computed(move || store.read(|s| s.maintenance_lock.blocks_mutations()));
    let todo_summary = computed(move || {
        store.read(|s| {
            let turn_id = s
                .threads
                .iter()
                .find(|t| t.id == s.active_thread_id)
                .and_then(|t| t.active_turn_id.clone());
            let turn = turn_id?;
            s.todos_by_turn.get(&turn).cloned().map(|items| {
                let done = items.iter().filter(|i| i.done).count();
                let total = items.len();
                let pct = if total == 0 {
                    0.0
                } else {
                    (done as f32 / total as f32) * 100.0
                };
                (done, total, pct, turn)
            })
        })
    });
    let active_live = computed(move || {
        store.read(|s| {
            let turn_id = s
                .threads
                .iter()
                .find(|t| t.id == s.active_thread_id)
                .and_then(|t| t.active_turn_id.clone());
            turn_id.and_then(|tid| {
                s.live_steps
                    .iter()
                    .rev()
                    .find(|step| step.turn_id == tid)
                    .cloned()
            })
        })
    });

    view()
        .test_id("desktop-chat-view")
        .flex_1()
        .p_4()
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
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
                                    "desktop-cancel-turn-btn",
                                    "Cancel turn",
                                    ButtonVariant::Outline,
                                    ButtonSize::Sm,
                                    Some("square"),
                                    lock_blocks,
                                    move || store.cancel_turn(&thread_id, &turn_id),
                                )
                                .into_element(),
                                None => view().into_element(),
                            })
                        }))
                        .child(status_chip(
                            "desktop-runtime-chip",
                            move || {
                                active_thread.with(|opt| match opt {
                                    Some(t) if t.tool_gate_supported => SharedString::from(
                                        format!("{} · ToolGate", t.runtime_label),
                                    ),
                                    Some(t) => SharedString::from(format!(
                                        "{} · Ask/Card only",
                                        t.runtime_label
                                    )),
                                    None => SharedString::from("No runtime"),
                                })
                            },
                            BadgeVariant::Outline,
                        )),
                ),
        )
        .child(when(
            move || store.read(|s| !matches!(s.maintenance_lock, MaintenanceLockState::Unlocked)),
            move || {
                inline_notice(
                    "desktop-maintenance-banner",
                    AlertVariant::Warning,
                    "Update handover lock active",
                    move || store.read(|s| s.maintenance_lock.label()),
                    true,
                )
            },
        ))
        .child(when(
            move || todo_summary.with(Option::is_some),
            move || {
                view()
                    .p_3()
                    .rounded(move || theme().radius)
                    .border_1()
                    .border_color(move || theme().border)
                    .bg(move || theme().card)
                    .gap_2()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(progress_bar(
                                "desktop-todo-progress",
                                move || todo_summary.with(|t| t.as_ref().map(|v| v.2)),
                                move || {
                                    todo_summary.with(|t| {
                                        t.as_ref().map(|(done, total, _, turn)| {
                                            SharedString::from(format!(
                                                "{} · {done}/{total} todos",
                                                turn.as_str()
                                            ))
                                        })
                                    })
                                },
                                move || {
                                    todo_summary.with(|t| {
                                        t.as_ref()
                                            .map(|(_, _, pct, _)| {
                                                SharedString::from(format!("{pct:.0}%"))
                                            })
                                            .unwrap_or_default()
                                    })
                                },
                            )),
                    )
                    .child(caption_text(move || {
                        active_live.with(|opt| match opt {
                            Some(step) => {
                                SharedString::from(format!("Live #{}: {}", step.seq, step.summary))
                            }
                            None => SharedString::from("Waiting for live steps"),
                        })
                    }))
            },
        ))
        .child(divider(SeparatorOrientation::Horizontal))
        // Virtualized chat messages strictly keyed by MessageKey with zero per-cell signals.
        .child(
            list(
                move || thread_messages.with(Vec::len),
                move |at| {
                    let msg = computed(move || {
                        thread_messages.with(|list| list.get(at.index()).cloned())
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
                                Some(MessageAuthor::System) => theme().muted,
                                _ => theme().card,
                            })
                        })
                        .gap_1()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    text(move || {
                                        msg.with(|m| match m.as_ref().map(|x| x.author) {
                                            Some(MessageAuthor::Owner) => SharedString::from("You"),
                                            Some(MessageAuthor::Assistant) => {
                                                SharedString::from("Boki")
                                            }
                                            Some(MessageAuthor::System) => {
                                                SharedString::from("System")
                                            }
                                            None => SharedString::default(),
                                        })
                                    })
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(move || theme().muted_foreground),
                                )
                                .child(mono_text(move || {
                                    msg.with(|m| {
                                        m.as_ref()
                                            .and_then(|x| x.delivery_note.clone())
                                            .unwrap_or_default()
                                    })
                                })),
                        )
                        .child(body_text(move || {
                            msg.with(|m| m.as_ref().map(|x| x.text.clone()).unwrap_or_default())
                        }))
                },
            )
            .test_id("desktop-message-list")
            .keys(move || {
                thread_messages
                    .with(|list| list.iter().map(|m| m.key.0.clone()).collect::<Vec<_>>())
            })
            .estimated_item_size(px(72.0))
            .row_gap(px(8.0))
            .empty(caption_text("No messages in this thread yet."))
            .flex_1(),
        )
        // 0..=1 head approval bar with explicit actor, target, impact, and choice labels.
        .child(dynamic(move || {
            let approval = active_approval.get();
            untracked(move || match approval {
                Some(item) => desktop_approval_bar(store, item, lock_blocks).into_element(),
                None => view().into_element(),
            })
        }))
        .child(
            view()
                .gap_2()
                .child(field_group_textarea(
                    "desktop-composer-input",
                    "Message Boki",
                    "Ask a question or give a task...",
                    move || Some(draft.get()),
                    lock_blocks,
                    move |value: &SharedString| draft.set(value.clone()),
                ))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(caption_text(move || {
                            let pending = store.read(|s| s.pending_requests.len());
                            if pending == 0 {
                                SharedString::from("Receipt-only ack · 15s RequestKey watchdog")
                            } else {
                                SharedString::from(format!(
                                    "{pending} tracked request(s) · settled by Host Receipt only"
                                ))
                            }
                        }))
                        .child(action_button(
                            "desktop-send-btn",
                            "Send",
                            ButtonVariant::Default,
                            ButtonSize::Sm,
                            Some("send"),
                            move || lock_blocks.get() || draft.with(|d| d.trim().is_empty()),
                            move || {
                                let thread_id =
                                    store.read_untracked(|s| s.active_thread_id.clone());
                                let body = draft.get_untracked();
                                match store.send_owner_message(
                                    &thread_id,
                                    &body,
                                    unix_ms() as u64,
                                    false,
                                ) {
                                    Ok((req, _msg)) => {
                                        draft.set(SharedString::default());
                                        toast_info(format!("Sent {}", req.as_str()));
                                    }
                                    Err(err) => {
                                        toast_error(err);
                                    }
                                }
                            },
                        )),
                ),
        )
}

fn desktop_approval_bar(
    store: BokiStore,
    item: PendingApproval,
    lock_blocks: Memo<bool>,
) -> impl IntoElement {
    let thread_id = store.read_untracked(|s| s.active_thread_id.clone());
    let approval_id = item.approval_id.clone();

    card_section(
        "desktop-approval-bar",
        format!("{} · {}", item.reason.label(), item.actor),
        Some(item.target.clone()),
        CardVariant::Warning,
        CardSize::Sm,
        view()
            .gap_2()
            .child(body_text(format!("Impact: {}", item.impact)))
            .child(caption_text(format!(
                "Turn {} · Attempt {} · single head PendingApproval",
                item.turn_id.as_str(),
                item.attempt_id
            )))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .children(item.choices.into_iter().map(move |choice| {
                        let tid = thread_id.clone();
                        let aid = approval_id.clone();
                        let cid = choice.id.clone();
                        let variant = if choice.desktop_only {
                            ButtonVariant::Secondary
                        } else if choice.approve {
                            ButtonVariant::Default
                        } else {
                            ButtonVariant::Destructive
                        };
                        let test_id: &'static str = match choice.id.as_ref() {
                            "approve-once" => "desktop-approve-once",
                            "reject" => "desktop-approve-reject",
                            "always-allow" => "desktop-approve-always-allow",
                            _ => "desktop-approve-choice",
                        };
                        action_button(
                            test_id,
                            choice.label,
                            variant,
                            ButtonSize::Sm,
                            None,
                            lock_blocks,
                            move || {
                                if let Err(err) = store.decide_approval(&tid, &aid, &cid, false) {
                                    toast_error(err);
                                }
                            },
                        )
                    })),
            ),
    )
}
