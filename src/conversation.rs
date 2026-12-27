//! One conversation as both layouts draw it: Boki's state at the top, the messages, what the turn
//! is doing, the question it stops at, and the message box.

use nsh_core::prelude::*;
use nsh_core::time::unix_ms;
use nsh_design::{ButtonVariant, toast_error};

use crate::corgi::{corgi_indicator, needs_you_reason_slug, thread_status_slug};
use crate::store::{
    ApprovalChoice, BokiStore, MessageAuthor, MessageItem, PendingApproval, PendingRequestStatus,
    ThreadKind, ThreadStatus, ThreadSummary,
};
use crate::ui::{
    Approval, ApprovalAction, ComposerIds, approval_card, bubble, caption, chat_empty, composer,
    say, service_name, thread_title, tr, turn_progress,
};

/// The names a layout's conversation answers to in tests.
#[derive(Clone, Copy)]
pub struct ChatIds {
    pub messages: &'static str,
    pub approval: &'static str,
    pub approve_once: &'static str,
    pub reject: &'static str,
    pub always_allow: &'static str,
    pub choice: &'static str,
    pub progress: &'static str,
    pub runtime: &'static str,
    pub composer: ComposerIds,
}

/// The selected thread, read from the store.
#[derive(Clone, Copy)]
pub struct Conversation {
    store: BokiStore,
    ids: ChatIds,
    mobile: bool,
    draft: Signal<SharedString>,
    thread: Memo<Option<ThreadSummary>>,
    messages: Memo<Vec<MessageItem>>,
    approval: Memo<Option<PendingApproval>>,
    /// The turn Stop would end: `(thread, turn)`.
    turn: Memo<Option<(SharedString, SharedString)>>,
    /// Nothing may be sent or decided now.
    held: Memo<bool>,
}

impl Conversation {
    /// `held` is the layout's own reason to wait, on top of there being no thread.
    pub fn new(store: BokiStore, ids: ChatIds, mobile: bool, held: Memo<bool>) -> Self {
        let thread = computed(move || {
            store.read(|s| {
                s.threads
                    .iter()
                    .find(|t| t.id == s.active_thread_id)
                    .cloned()
            })
        });
        let messages = computed(move || {
            store.read(|s| {
                s.messages
                    .iter()
                    .filter(|m| m.thread_id == s.active_thread_id)
                    .cloned()
                    .collect::<Vec<_>>()
            })
        });
        let approval =
            computed(move || store.read(|s| s.pending_approvals.get(&s.active_thread_id).cloned()));
        let turn = computed(move || {
            thread.with(|t| {
                t.as_ref()
                    .filter(|t| {
                        matches!(
                            t.status,
                            ThreadStatus::Working | ThreadStatus::Waiting | ThreadStatus::NeedsYou
                        )
                    })
                    .and_then(|t| {
                        t.active_turn_id
                            .as_ref()
                            .map(|turn| (t.id.clone(), turn.0.clone()))
                    })
            })
        });
        Self {
            store,
            ids,
            mobile,
            draft: signal(SharedString::default()),
            thread,
            messages,
            approval,
            turn,
            held,
        }
    }

    /// Boki, the thread's name, and its state.
    pub fn header(self) -> impl IntoElement {
        let thread = self.thread;
        corgi_indicator()
            .thread_id(move || {
                thread.with(|t| t.as_ref().map_or_else(|| "none".into(), |t| t.id.clone()))
            })
            .is_main(move || {
                thread.with(|t| t.as_ref().is_some_and(|t| t.kind == ThreadKind::Main))
            })
            .status(move || {
                thread.with(|t| {
                    SharedString::from(
                        t.as_ref()
                            .map_or("waiting", |t| thread_status_slug(t.status)),
                    )
                })
            })
            .needs_you_reason(move || {
                thread.with(|t| {
                    t.as_ref()
                        .and_then(|t| t.needs_you_reason)
                        .map(|r| SharedString::from(needs_you_reason_slug(r)))
                })
            })
            .review_seq(move || thread.with(|t| t.as_ref().map_or(0, |t| t.review_seq)))
            .status_text(move || {
                thread.with(|t| t.as_ref().map_or_else(|| "Boki".into(), thread_title))
            })
    }

    /// The messages, newest at the foot; ideas for a first one while there is none.
    pub fn messages(self) -> impl IntoElement {
        let empty = computed(move || self.messages.with(Vec::is_empty));
        dynamic(move || {
            if empty.get() {
                untracked(|| self.first_message().into_element())
            } else {
                untracked(|| self.message_list().into_element())
            }
        })
    }

    fn first_message(self) -> impl IntoElement {
        let draft = self.draft;
        scroll()
            .keyboard_taps(KeyboardTaps::Handled)
            .app_class("flex-1")
            .child(
                view()
                    .app_class("w-full max-w-3xl self-center gap-6 px-6 py-16")
                    .child(text(move || tr("chat.hello")).app_class(if self.mobile {
                        "text-center font-(family-name:--font-serif) text-2xl font-semibold text-foreground"
                    } else {
                        "text-center font-(family-name:--font-serif) text-3xl font-semibold text-foreground"
                    }))
                    .child(chat_empty(move |idea| draft.set(idea))),
            )
    }

    fn message_list(self) -> impl IntoElement {
        let messages = self.messages;
        let store = self.store;
        list(
            move || messages.with(Vec::len),
            move |at| {
                let message = computed(move || messages.with(|list| list.get(at.index()).cloned()));
                let author = computed(move || {
                    message.with(|m| m.as_ref().map_or(MessageAuthor::System, |m| m.author))
                });
                let body = computed(move || {
                    message.with(|m| match m {
                        Some(m) if m.author == MessageAuthor::System => say(&m.text),
                        Some(m) => m.text.clone(),
                        None => SharedString::default(),
                    })
                });
                let note = computed(move || {
                    let key = message.with(|m| m.as_ref().map(|m| m.key.clone()))?;
                    store.read(|s| {
                        s.pending_requests
                            .iter()
                            .find(|r| r.message_key == key)
                            .and_then(|r| match r.status {
                                PendingRequestStatus::InFlight => Some(tr("chat.sending")),
                                PendingRequestStatus::Retrying => Some(tr("chat.retrying")),
                                PendingRequestStatus::Rejected { .. } => Some(tr("chat.notSent")),
                                PendingRequestStatus::Settled(_) => None,
                            })
                    })
                });
                view()
                    .app_class("w-full max-w-3xl self-center px-6")
                    .child(bubble(author, body, note))
            },
        )
        .test_id(self.ids.messages)
        .keyboard_taps(KeyboardTaps::Handled)
        .keys(move || {
            messages.with(|list| list.iter().map(|m| m.key.0.clone()).collect::<Vec<_>>())
        })
        .estimated_item_size(px(64.0))
        .row_gap(px(12.0))
        .content_padding_y(px(16.0))
        .follow_end(Some(px(120.0)))
        .flex_1()
    }

    /// What stands over the message box: the running turn's steps, or its question.
    pub fn attention(self) -> impl IntoElement {
        let store = self.store;
        let count = computed(move || {
            let turn = self.turn.get()?.1;
            store.read(|s| {
                s.todos_by_turn
                    .iter()
                    .find(|(id, _)| id.0 == turn)
                    .map(|(_, items)| (items.iter().filter(|i| i.done).count(), items.len()))
                    .filter(|(_, total)| *total > 0)
            })
        });
        let step = computed(move || {
            let turn = self.turn.get()?.1;
            store.read(|s| {
                s.live_steps
                    .iter()
                    .rev()
                    .find(|step| step.turn_id.0 == turn)
                    .map(|step| step.summary.clone())
            })
        });
        let progress = computed(move || {
            self.approval.with(Option::is_none)
                && (count.with(Option::is_some) || step.with(Option::is_some))
        });
        view()
            .child(when(
                move || progress.get(),
                move || {
                    view()
                        .app_class("pb-3")
                        .child(turn_progress(self.ids.progress, step, count))
                },
            ))
            .child(dynamic(move || match self.approval.get() {
                Some(ask) => untracked(|| {
                    view()
                        .app_class("pb-3")
                        .child(self.question(ask))
                        .into_element()
                }),
                None => view().into_element(),
            }))
    }

    fn question(self, ask: PendingApproval) -> impl IntoElement {
        let store = self.store;
        let mobile = self.mobile;
        let thread_id = store.read_untracked(|s| s.active_thread_id.clone());
        let answered = computed(move || {
            self.held.get() || (mobile && store.read(|s| s.approval_in_flight.is_some()))
        });
        // A phone never offers what only the computer may grant.
        let mut choices: Vec<_> = ask
            .choices
            .into_iter()
            .filter(|c| !(mobile && c.desktop_only))
            .collect();
        choices.sort_by_key(|c| match (c.approve, c.desktop_only) {
            (false, _) => 0,
            (true, true) => 1,
            (true, false) => 2,
        });
        let title = match ask.reason {
            crate::store::NeedsYouReason::Question => "ask.question",
            crate::store::NeedsYouReason::Card => "ask.card",
            crate::store::NeedsYouReason::ToolApproval => "ask.tool",
        };
        let approval_id = ask.approval_id;
        let ids = self.ids;
        approval_card(Approval {
            test_id: ids.approval,
            title: (move || tr(title)).into_reactive(),
            target: say(&ask.target),
            detail: ask.impact,
            disabled: answered,
            actions: choices
                .into_iter()
                .map(move |choice| {
                    let ApprovalChoice {
                        id,
                        label,
                        approve,
                        desktop_only,
                    } = choice;
                    let (test_id, label) = match id.as_ref() {
                        "approve-once" => {
                            (ids.approve_once, (move || tr("ask.allow")).into_reactive())
                        }
                        "reject" => (ids.reject, (move || tr("ask.reject")).into_reactive()),
                        "always-allow" => {
                            (ids.always_allow, (move || tr("ask.always")).into_reactive())
                        }
                        _ => (ids.choice, label.into_reactive()),
                    };
                    let (thread_id, approval_id) = (thread_id.clone(), approval_id.clone());
                    ApprovalAction {
                        test_id,
                        label,
                        variant: if approve && !desktop_only {
                            ButtonVariant::Default
                        } else {
                            ButtonVariant::Outline
                        },
                        on_press: Box::new(move || {
                            if let Err(err) =
                                store.decide_approval(&thread_id, &approval_id, &id, mobile)
                            {
                                toast_error(say(&err));
                            }
                        }),
                    }
                })
                .collect(),
        })
    }

    /// The message box.
    pub fn composer(self) -> impl IntoElement {
        let store = self.store;
        let mobile = self.mobile;
        let draft = self.draft;
        let turn = self.turn;
        let disabled = computed(move || self.held.get() || self.thread.with(Option::is_none));
        composer(
            self.ids.composer,
            draft,
            disabled,
            computed(move || turn.with(Option::is_some)),
            view().test_id(self.ids.runtime).child(caption(move || {
                self.thread.with(|t| {
                    t.as_ref()
                        .map(|t| service_name(&t.runtime_label))
                        .unwrap_or_default()
                })
            })),
            move || {
                let thread = store.read_untracked(|s| s.active_thread_id.clone());
                let body = draft.get_untracked();
                match store.send_owner_message(&thread, &body, unix_ms() as u64, mobile) {
                    Ok(_) => draft.set(SharedString::default()),
                    Err(err) => {
                        toast_error(say(&err));
                    }
                }
            },
            move || {
                if let Some((thread, turn)) = turn.get_untracked() {
                    store.cancel_turn(&thread, &turn);
                }
            },
        )
    }
}
