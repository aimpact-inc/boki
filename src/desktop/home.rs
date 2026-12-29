//! Home: what waits for the owner, what comes next, what just finished, and the latest chats.

use byok_bot_collaboration::rules::{Answers, Card, OutboxItem, Proposal, Question, Subject};
use nsh_core::prelude::*;
use nsh_design::ButtonVariant;

use super::bots::chief_pick;
use super::nav::{Nav, bot_name, panel_btn, sidebar_btn};
use super::thread_row;
use crate::board::{BoardAction, topic_effective_status};
use crate::conversation::thread_name;
use crate::store::{BokiState, ThreadStatus};
use crate::ui::{
    Approval, ApprovalAction, Line, approval_card, bar, bar_title, btn, caption, column, face,
    icon_tile, label, line_row, panel, primary_btn, quiet_btn, row, row_text, rows, section,
    text_input, thread_look, tr, when_at,
};

/// How many of each list home shows; search finds the rest.
const SHOWN: usize = 5;
const CHATS: usize = 20;

pub fn home_page(nav: Nav) -> impl IntoElement {
    view()
        .test_id("home-page")
        .flex_1()
        .child(
            bar()
                .child(sidebar_btn(nav))
                .child(bar_title(move || tr("nav.home")))
                .child(chief_pick(nav, None))
                .child(panel_btn(nav)),
        )
        .child(
            scroll()
                .keyboard_taps(KeyboardTaps::Handled)
                .app_class("flex-1")
                .child(
                    column("gap-8 py-8")
                        .child(waiting(nav))
                        .child(coming_up(nav))
                        .child(finished(nav))
                        .child(chats(nav)),
                ),
        )
}

fn waiting(nav: Nav) -> impl IntoElement {
    let asks = computed(move || {
        nav.board.with(|b| {
            let others = b
                .inbox
                .iter()
                // The questions themselves stand above.
                .filter(|i| !matches!(i.subject, Subject::Question { .. } | Subject::Card { .. }))
                .cloned()
                .collect::<Vec<_>>();
            (b.questions.clone(), b.cards.clone(), others)
        })
    });
    dynamic(move || {
        let (questions, cards, others) = asks.get();
        if questions.is_empty() && cards.is_empty() && others.is_empty() {
            return None;
        }
        untracked(move || {
            let mut body = view()
                .app_class("gap-3")
                .children(questions.into_iter().map(|q| question(nav, q)))
                .children(cards.into_iter().map(|c| card(nav, c)));
            if !others.is_empty() {
                body = body.child(rows().children(others.into_iter().map(|i| waiting_row(nav, i))));
            }
            Some(section("status.needsYou", body))
        })
    })
}

/// The conversation an inbox entry is about, and the words for what happened there.
pub fn entry_words(state: &BokiState, item: &OutboxItem) -> (SharedString, &'static str) {
    let kind = match item.subject {
        Subject::Answer { .. } => "home.answered",
        Subject::Question { .. } | Subject::Card { .. } => "status.needsYou",
        Subject::ToolApproval { .. } => "home.asks",
        Subject::Failed { .. } => "home.failed",
        Subject::Blocked { .. } => "home.stuck",
        Subject::Review { .. } => "home.review",
    };
    let title = state
        .threads
        .iter()
        .find(|t| t.id.as_ref() == item.thread.as_str())
        .map_or_else(
            || bot_name(&state.board, item.bot.as_str()),
            |t| thread_name(state, t),
        );
    (title, kind)
}

fn waiting_row(nav: Nav, item: OutboxItem) -> impl IntoElement {
    let (title, kind) = nav.store.read(|s| entry_words(s, &item));
    let thread = item.thread.to_string();
    let closes = matches!(
        item.subject,
        Subject::Answer { .. } | Subject::Failed { .. }
    );
    let subject = item.subject;
    let seen = subject.clone();
    row()
        .test_id("waiting-row")
        .child(face(SharedString::from(item.bot.to_string()), false))
        .child(row_text(title, move || tr(kind)))
        .child(closes.then(|| {
            quiet_btn(
                "waiting-done",
                move || tr("action.done"),
                move || nav.busy(),
                move || {
                    nav.act(BoardAction::Acknowledge {
                        subject: subject.clone(),
                        resolve: true,
                    });
                },
            )
            .into_element()
        }))
        .child(btn(
            "waiting-open",
            move || tr("action.open"),
            ButtonVariant::Outline,
            false,
            move || {
                if closes {
                    nav.act(BoardAction::Acknowledge {
                        subject: seen.clone(),
                        resolve: false,
                    });
                }
                nav.open_chat(&thread);
            },
        ))
}

/// The bot a thread belongs to.
fn asker(nav: Nav, thread: &str) -> SharedString {
    nav.store.read(|s| s.speaker(thread))
}

fn question(nav: Nav, question: Question) -> AnyElement {
    let name = asker(nav, question.about.thread.as_str());
    let busy = computed(move || nav.busy());
    let id = question.id;
    match question.answers {
        Answers::Choice(choices) => approval_card(Approval {
            test_id: "home-question",
            title: name.into_reactive(),
            target: question.text.into(),
            detail: choices
                .options()
                .iter()
                .filter_map(|o| o.consequence.as_ref().map(|c| format!("{}: {c}", o.label)))
                .collect::<Vec<_>>()
                .join("\n")
                .into(),
            disabled: busy,
            actions: choices
                .options()
                .iter()
                .map(|option| {
                    let (id, answer) = (id.clone(), option.id.clone());
                    ApprovalAction {
                        test_id: "home-choice",
                        label: SharedString::from(option.label.clone()).into_reactive(),
                        variant: if option.id == choices.recommended() {
                            ButtonVariant::Default
                        } else {
                            ButtonVariant::Outline
                        },
                        on_press: Box::new(move || {
                            nav.act(BoardAction::Answer {
                                question: id.clone(),
                                answer: answer.clone(),
                            });
                        }),
                    }
                })
                .collect(),
        })
        .into_element(),
        Answers::Text => {
            let answer = signal(SharedString::default());
            let reply = move || {
                let words = answer.get_untracked().trim().to_owned();
                if !words.is_empty() && !busy.get_untracked() {
                    nav.act(BoardAction::Answer {
                        question: id.clone(),
                        answer: words,
                    });
                }
            };
            let enter = reply.clone();
            panel("home-question")
                .child(caption(name))
                .child(label(question.text))
                .child(
                    view()
                        .app_class("flex-row items-center gap-2")
                        .child(
                            view()
                                .app_class("min-w-0 flex-1")
                                .on_key_down(move |e: &KeyEvent| {
                                    if e.key == "Enter" {
                                        enter();
                                    }
                                })
                                .child(text_input(
                                    "home-answer",
                                    "home.answer",
                                    "home.answer",
                                    false,
                                    answer,
                                )),
                        )
                        .child(primary_btn(
                            "home-reply",
                            move || tr("chat.send"),
                            move || busy.get() || answer.with(|a| a.trim().is_empty()),
                            reply,
                        )),
                )
                .into_element()
        }
    }
}

fn card(nav: Nav, card: Card) -> AnyElement {
    let name = asker(nav, card.about.thread.as_str());
    let decide = |approve: bool| {
        let (id, digest) = (card.id.clone(), card.digest.clone());
        Box::new(move || {
            nav.act(BoardAction::Decide {
                card: id.clone(),
                shown: digest.clone(),
                approve,
            });
        }) as Box<dyn Fn()>
    };
    let mut actions = vec![ApprovalAction {
        test_id: "home-reject",
        label: (move || tr("ask.reject")).into_reactive(),
        variant: ButtonVariant::Outline,
        on_press: decide(false),
    }];
    let (title, target, detail) = match &card.proposal {
        Proposal::Action(action) => {
            actions.push(ApprovalAction {
                test_id: "home-allow",
                label: (move || tr("ask.allow")).into_reactive(),
                variant: ButtonVariant::Default,
                on_press: decide(true),
            });
            let mut detail = readable(&action.draft);
            if let byok_bot_collaboration::rules::Target::Connection { label, .. } = &action.target
            {
                detail = format!("{label}\n{detail}");
            }
            ("ask.card", action.summary.clone(), detail)
        }
        // Only the settings can allow something for good.
        Proposal::Rule { kind, reason, .. } => ("ask.rule", kind.action.clone(), reason.clone()),
    };
    approval_card(Approval {
        test_id: "home-card",
        title: (move || SharedString::from(format!("{name} · {}", tr(title)))).into_reactive(),
        target: target.into(),
        detail: detail.trim().to_owned().into(),
        disabled: computed(move || nav.busy()),
        actions,
    })
    .into_element()
}

/// What an action would send, one fact to a line. It arrives as JSON.
fn readable(draft: &str) -> String {
    let Ok(serde_json::Value::Object(fields)) = serde_json::from_str(draft) else {
        return draft.to_owned();
    };
    fields
        .iter()
        .map(|(name, value)| match value {
            serde_json::Value::String(text) => format!("{name}: {text}"),
            other => format!("{name}: {other}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn quiet() -> Memo<bool> {
    computed(|| false)
}

fn coming_up(nav: Nav) -> impl IntoElement {
    let next = computed(move || {
        nav.board.with(|b| {
            let mut next: Vec<_> = b
                .automation
                .routines
                .iter()
                .filter_map(|r| {
                    Some((
                        r.next?,
                        r.id.to_string(),
                        bot_name(b, r.bot.as_str()),
                        SharedString::from(r.prompt.title().as_str().to_owned()),
                    ))
                })
                .collect();
            next.sort_by_key(|n: &(u64, String, SharedString, SharedString)| n.0);
            next.truncate(SHOWN);
            next
        })
    });
    dynamic(move || {
        let next = next.get();
        if next.is_empty() {
            return None;
        }
        untracked(move || {
            Some(section(
                "home.next",
                view()
                    .app_class("-mx-2 gap-0.5")
                    .children(next.into_iter().map(|(at, id, bot, title)| {
                        let detail = SharedString::from(format!("{bot} · {}", when_at(at)));
                        line_row(
                            "upcoming-task",
                            Line {
                                title: computed(move || title.clone()),
                                detail: computed(move || detail.clone()),
                                look: computed(|| thread_look(ThreadStatus::Idle)),
                                unread: quiet(),
                                selected: quiet(),
                            },
                            false,
                            icon_tile("calendar-clock"),
                            view(),
                            move || nav.open_chat(&id),
                        )
                    })),
            ))
        })
    })
}

fn finished(nav: Nav) -> impl IntoElement {
    let results = computed(move || {
        nav.board.with(|b| {
            let mut topics: Vec<_> = b
                .topics
                .iter()
                .filter(|t| t.last_delivery_id.is_some() && !t.archived)
                .collect();
            topics.sort_by_key(|t| std::cmp::Reverse(t.changed_seq));
            topics
                .into_iter()
                .take(SHOWN)
                .map(|t| {
                    (
                        t.id.clone(),
                        SharedString::from(t.title.clone()),
                        SharedString::from(t.summary.clone()),
                        topic_effective_status(t),
                    )
                })
                .collect::<Vec<_>>()
        })
    });
    dynamic(move || {
        let results = results.get();
        if results.is_empty() {
            return None;
        }
        untracked(move || {
            Some(section(
                "home.finished",
                view()
                    .app_class("-mx-2 gap-0.5")
                    .children(results.into_iter().map(|(id, title, summary, status)| {
                        line_row(
                            "recent-result",
                            Line {
                                title: computed(move || title.clone()),
                                detail: computed(move || summary.clone()),
                                look: computed(move || super::channels::topic_look(status)),
                                unread: quiet(),
                                selected: quiet(),
                            },
                            false,
                            icon_tile("hash"),
                            view(),
                            move || nav.open_topic(&id),
                        )
                    })),
            ))
        })
    })
}

fn chats(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    let ids = computed(move || {
        store.read(|s| {
            s.threads
                .iter()
                .take(CHATS)
                .map(|t| t.id.clone())
                .collect::<Vec<_>>()
        })
    });
    section(
        "home.chats",
        view()
            .test_id("thread-list")
            .app_class("-mx-2 gap-0.5")
            .child(dynamic(move || {
                let ids = ids.get();
                untracked(move || {
                    view()
                        .app_class("gap-0.5")
                        .children(ids.into_iter().map(|id| {
                            let thread = computed(move || {
                                store.read(|s| s.threads.iter().find(|t| t.id == id).cloned())
                            });
                            thread_row(nav, "thread-row", thread, thread_name)
                        }))
                })
            })),
    )
}
