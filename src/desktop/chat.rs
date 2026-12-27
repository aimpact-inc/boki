//! Desktop thread chat view with Boki Corgi product header, virtualized chat bubbles keyed by
//! [`crate::store::MessageKey`], `Live` step & `todo_progress` summary, `0..=1` head
//! `PendingApproval` bar (with desktop-only `AlwaysAllow`), and composer with `RequestKey` retry.

use nsh_base::theme;
use nsh_core::prelude::*;
use nsh_core::time::unix_ms;
use nsh_design::{
    AlertVariant, BadgeVariant, ButtonSize, ButtonVariant, CardSize, CardVariant,
    SeparatorOrientation, toast_error,
};

use crate::corgi::{corgi_indicator, needs_you_reason_slug, thread_status_slug};
use crate::store::{
    BokiStore, MaintenanceLockState, MessageAuthor, PendingApproval, ThreadKind, ThreadStatus,
};
use crate::ui::{
    action_button, body_text, caption_text, card_section, divider, inline_notice, progress_bar,
    status_chip,
};

use crate::board::split_reply;

/// Active thread chat screen on desktop.
pub fn chat_view(store: BokiStore) -> impl IntoElement {
    let voice = super::voice::Voice::new(store);
    let parsed = stored(PlainRows::default());
    let active_id = computed(move || store.read(|s| s.active_thread_id.clone()));
    effect(move || {
        let _ = active_id.get();
        parsed.replace(PlainRows::default());
    });
    let draft = computed(move || {
        store.read(|s| {
            s.drafts
                .get(&s.active_thread_id)
                .cloned()
                .unwrap_or_default()
        })
    });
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
            None => SharedString::from(crate::ui::locale::l("No thread selected")),
        })
    });
    let speaker = computed(move || store.read(|s| s.speaker(&s.active_thread_id)));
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
    let dismissed = signal(None::<crate::store::MessageKey>);
    let latest = computed(move || {
        store.read(|s| {
            let index = s.messages.index(&s.active_thread_id);
            let row = s.messages.get(index.last()?.0)?;
            (row.author == MessageAuthor::Assistant).then(|| row.key.clone())
        })
    });
    let offered = computed(move || {
        if voice.listening()
            || !super::settings::suggests()
            || !draft.get().is_empty()
            || dismissed.get() == latest.get()
        {
            return None;
        }
        store.read(|s| {
            let index = s.messages.index(&s.active_thread_id);
            let row = s.messages.get(index.last()?.0)?;
            if row.author != MessageAuthor::Assistant
                || s.pending_requests.iter().any(|p| {
                    p.thread_id == s.active_thread_id
                        && matches!(
                            p.status,
                            crate::store::PendingRequestStatus::InFlight
                                | crate::store::PendingRequestStatus::Retrying
                        )
                })
            {
                return None;
            }
            split_reply(&row.text)
                .1
                .map(|s| SharedString::from(s.to_owned()))
        })
    });
    let accept = move || {
        if let Some(suggestion) = offered.get_untracked() {
            dismissed.set(latest.get_untracked());
            voice.release(false);
            store.update(|s| {
                s.drafts.insert(s.active_thread_id.clone(), suggestion);
            });
        }
    };
    let lock_blocks = computed(move || store.read(|s| s.maintenance_lock.blocks_mutations()));
    let active_turn =
        computed(move || active_thread.with(|t| t.as_ref().and_then(|t| t.active_turn_id.clone())));
    let todo_summary = computed(move || {
        let turn = active_turn.get()?;
        store.progress.with(|s| {
            s.todos_by_turn.get(&turn).map(|items| {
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
        let turn_id = active_turn.get();
        store.progress.with(|s| {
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
        .app_class("w-full max-w-3xl self-center px-5 pb-4 gap-3")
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
                                    crate::ui::locale::l("Cancel turn"),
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
                                    Some(t) if t.tool_gate_supported => {
                                        SharedString::from(crate::ui::locale::local_format!(
                                            "{} · ToolGate",
                                            "{} · 工具审批",
                                            "{} · 工具審批",
                                            t.runtime_label
                                        ))
                                    }
                                    Some(t) => {
                                        SharedString::from(crate::ui::locale::local_format!(
                                            "{} · Ask/Card only",
                                            "{} · 仅支持提问与卡片",
                                            "{} · 僅支援提問與卡片",
                                            t.runtime_label
                                        ))
                                    }
                                    None => SharedString::from(crate::ui::locale::l("No runtime")),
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
                    crate::ui::locale::l("Update handover lock active"),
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
                                            SharedString::from(crate::ui::locale::local_format!(
                                                "{} · {done}/{total} todos",
                                                "{} · {done}/{total} 项待办",
                                                "{} · {done}/{total} 項待辦",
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
                            Some(step) => SharedString::from(crate::ui::locale::local_format!(
                                "Live #{}: {}",
                                "实时进度 #{} · {}",
                                "實時進度 #{} · {}",
                                step.seq,
                                step.summary
                            )),
                            None => {
                                SharedString::from(crate::ui::locale::l("Waiting for live steps"))
                            }
                        })
                    }))
            },
        ))
        .child(divider(SeparatorOrientation::Horizontal))
        // Keep the key index small on progress updates. Only mounted rows need message bodies.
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
                    message_cell(msg, speaker, parsed)
                },
            )
            .test_id("desktop-message-list")
            .key_at(move |i| thread_messages.with(|rows| rows[i].1.clone()))
            .estimated_item_size(px(72.0))
            .row_gap(px(8.0))
            .empty(caption_text(crate::ui::locale::l(
                "No messages in this thread yet.",
            )))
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
            view().child(
                nsh_design::input_group()
                    .app_class("rounded-2xl")
                    .child(
                        view()
                            .flex_1()
                            .on_key_down(move |e: &KeyEvent| {
                                if !lock_blocks.get_untracked()
                                    && matches!(e.key.as_ref(), "Tab" | "ArrowRight")
                                {
                                    accept()
                                }
                            })
                            .child(
                                nsh_design::input_group_textarea()
                                    .test_id("desktop-composer-input")
                                    .accessibility_label(crate::ui::locale::l("Message"))
                                    .placeholder(move || {
                                        offered.get().unwrap_or_else(|| {
                                            crate::ui::locale::l("Write a message…").into()
                                        })
                                    })
                                    .value(move || Some(draft.get()))
                                    .disabled(lock_blocks)
                                    .on_change(move |s: &SharedString| {
                                        dismissed.set(latest.get_untracked());
                                        voice.release(false);
                                        store.update(|state| {
                                            state
                                                .drafts
                                                .insert(state.active_thread_id.clone(), s.clone());
                                        })
                                    }),
                            ),
                    )
                    .child(
                        nsh_design::input_group_addon().child(
                            view()
                                .flex_1()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(caption_text(move || {
                                    store.read(|s| {
                                        if s.pending_requests.iter().any(|p| {
                                            p.thread_id == s.active_thread_id
                                                && matches!(
                                                p.status,
                                                crate::store::PendingRequestStatus::InFlight
                                                    | crate::store::PendingRequestStatus::Retrying
                                            )
                                        }) {
                                            SharedString::from(crate::ui::locale::l("Sending…"))
                                        } else {
                                            SharedString::default()
                                        }
                                    })
                                }))
                                .child(when(
                                    move || offered.get().is_some(),
                                    move || {
                                        action_button(
                                            "accept-next-prompt",
                                            crate::ui::locale::l("Use suggestion"),
                                            ButtonVariant::Ghost,
                                            ButtonSize::Sm,
                                            None,
                                            lock_blocks,
                                            accept,
                                        )
                                    },
                                ))
                                .child(voice.controls(lock_blocks))
                                .child(action_button(
                                    "desktop-send-btn",
                                    crate::ui::locale::l("Send"),
                                    ButtonVariant::Default,
                                    ButtonSize::Sm,
                                    Some("arrow-up"),
                                    move || {
                                        lock_blocks.get() || draft.with(|s| s.trim().is_empty())
                                    },
                                    move || {
                                        voice.release(false);
                                        let id =
                                            store.read_untracked(|s| s.active_thread_id.clone());
                                        match store.send_owner_message(
                                            &id,
                                            &draft.get_untracked(),
                                            unix_ms() as u64,
                                            false,
                                        ) {
                                            Ok(_) => store.update(|state| {
                                                state.drafts.remove(&id);
                                            }),
                                            Err(e) => {
                                                toast_error(e);
                                            }
                                        }
                                    },
                                )),
                        ),
                    ),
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
            .child(body_text(crate::ui::locale::local_format!(
                "Impact: {}",
                "影响范围：{}",
                "影響範圍：{}",
                item.impact
            )))
            .child(caption_text(crate::ui::locale::local_format!(
                "Turn {} · Attempt {} · single head PendingApproval",
                "执行轮次 {} · 尝试 {} · 当前待审批",
                "執行輪次 {} · 嘗試 {} · 當前待審批",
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

pub(super) fn markdown(
    source: String,
    revision: Option<u64>,
    value: SharedString,
) -> impl IntoElement {
    let mut controls = view().flex_row().child(copy(value.clone()));
    if let Some(menu) = super::connections::export(|| source, revision, &value) {
        controls = controls.child(menu);
    }
    view()
        .gap_1()
        .child(parse_body(value, None).render())
        .child(controls)
}

// Rows recycled by the virtual list can re-enter within a few frames.
// Remember only short, unformatted paragraphs, scoped to the current thread.
#[derive(Default)]
struct PlainRows {
    lines: std::collections::HashMap<SharedString, SharedString>,
    order: std::collections::VecDeque<SharedString>,
}
impl PlainRows {
    fn remember(&mut self, source: SharedString, line: SharedString) {
        if self.lines.len() >= 192
            && let Some(old) = self.order.pop_front()
        {
            self.lines.remove(&old);
        }
        self.order.push_back(source.clone());
        self.lines.insert(source, line);
    }
}
#[derive(Clone, PartialEq)]
enum Body {
    Line(SharedString),
    Rich(std::sync::Arc<nsh_base::text_view::Document>),
}
impl Body {
    fn render(self) -> AnyElement {
        match self {
            Self::Line(s) => text(s).text_sm().selectable(true).into_element(),
            Self::Rich(doc) => nsh_base::text_view()
                .document(Some(std::sync::Arc::unwrap_or_clone(doc)))
                .selectable(true)
                .gap_2()
                .text_sm()
                .into_element(),
        }
    }
}
fn parse_body(value: SharedString, cache: Option<Stored<PlainRows>>) -> Body {
    use nsh_base::text_view::{Block, Inline, Parser};
    let cache = cache.filter(|_| value.len() <= 2048);
    if let Some(line) = cache.and_then(|rows| rows.with(|v| v.lines.get(&value).cloned())) {
        return Body::Line(line);
    }
    let doc = Parser::new().markdown(&value);
    if let [Block::Paragraph { content, .. }] = doc.blocks.as_slice()
        && let [Inline::Text { text: raw }] = content.as_slice()
        && doc.footnotes.is_empty()
    {
        let line = if raw == value.as_ref() {
            value.clone()
        } else {
            raw.clone().into()
        };
        if let Some(rows) = cache {
            rows.with(|v| v.remember(value, line.clone()));
        }
        return Body::Line(line);
    }
    Body::Rich(doc.into())
}
fn copy(value: SharedString) -> impl IntoElement {
    nsh_design::copy_button()
        .compact(true)
        .value(value)
        .label(crate::ui::locale::l("Copy message"))
}

// A recycled NSH cell keeps its view until the author or paragraph kind changes.
// Stateful controls still follow message identity, including their open menus.
fn message_cell(
    msg: Memo<Option<crate::store::MessageItem>>,
    speaker: Memo<SharedString>,
    cache: Stored<PlainRows>,
) -> impl IntoElement {
    let author = computed(move || msg.with(|m| m.as_ref().map(|m| m.author)));
    let value = computed(move || {
        msg.with(|m| {
            let Some(m) = m else {
                return SharedString::default();
            };
            if m.author == MessageAuthor::Assistant
                && let (clean, Some(_)) = split_reply(&m.text)
            {
                return SharedString::from(clean.to_owned());
            }
            m.text.clone()
        })
    });
    dynamic(move || {
        let Some(role) = author.get() else {
            return view().into_element();
        };
        let mut line = view().app_class("gap-1 py-1");
        if role == MessageAuthor::Owner {
            let note = computed(move || {
                msg.with(|m| {
                    m.as_ref()
                        .filter(|m| m.turn_id.is_none())
                        .and_then(|m| m.delivery_note.clone())
                })
            });
            return line
                .child(
                    view()
                        .app_class("self-end max-w-xl rounded-xl px-4 py-3")
                        .bg(move || theme().color("bubble-user").unwrap_or(theme().secondary))
                        .child(body_text(move || value.get())),
                )
                .child(when(
                    move || note.with(Option::is_some),
                    move || caption_text(move || note.get().unwrap_or_default()),
                ))
                .into_element();
        }
        let answer = role == MessageAuthor::Assistant;
        let name = move || {
            if answer {
                speaker.get()
            } else {
                crate::ui::locale::l("System").into()
            }
        };
        let body = computed(move || parse_body(value.get(), Some(cache)));
        let mut header = view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                nsh_design::avatar()
                    .size(nsh_design::AvatarSize::Xs)
                    .name(name),
            )
            .child(text(name).text_sm().font_weight(FontWeight::MEDIUM));
        if answer {
            header = header.child(super::reports::create_button(move || {
                let m = msg.get_untracked()?;
                (m.author == MessageAuthor::Assistant)
                    .then(|| (m.key.as_str().to_owned(), value.get_untracked()))
            }));
        }
        let content = when(
            move || body.with(|v| matches!(v, Body::Line(_))),
            move || {
                text(move || match body.get() {
                    Body::Line(line) => line,
                    _ => SharedString::default(),
                })
                .text_sm()
                .selectable(true)
            },
        )
        .otherwise(move || dynamic(move || body.get().render()));
        let controls = dynamic(move || {
            let Some(m) = msg.get() else { return view() };
            let reply = value.get();
            let mut controls = view().flex_row().child(copy(reply.clone()));
            if let Some(menu) = super::connections::export(
                || serde_json::json!(["thread", m.thread_id.as_ref(), m.key.as_str()]).to_string(),
                None,
                &reply,
            ) {
                controls = controls.child(menu);
            }
            controls
        });
        line = line.child(header).child(
            view()
                .pl_1()
                .child(view().gap_1().child(content).child(controls)),
        );
        if answer {
            line = line.child(super::reports::message_chips(msg))
        }
        line.into_element()
    })
}
