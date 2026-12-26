use crate::{
    board::BoardAction as Act,
    store::{BokiStore, DesktopTab},
    ui::*,
};
use nsh_core::prelude::*;
use nsh_design::{ButtonSize, ButtonVariant};
type Field = Signal<SharedString>;
fn field(
    id: &'static str,
    title: &'static str,
    hint: &'static str,
    value: Field,
) -> impl IntoElement {
    field_group_input(
        id,
        title,
        hint,
        None,
        true,
        move || Some(value.get()),
        false,
        move |s| value.set(s.clone()),
    )
}
fn btn(
    id: &'static str,
    label: impl Into<SharedString>,
    primary: bool,
    f: impl Fn() + 'static,
) -> impl IntoElement {
    action_button(
        id,
        label.into(),
        if primary {
            ButtonVariant::Default
        } else {
            ButtonVariant::Outline
        },
        ButtonSize::Sm,
        None,
        false,
        f,
    )
}
fn item(store: BokiStore, label: impl Into<SharedString>, action: Act) -> impl IntoElement {
    btn("team-action", label, false, move || {
        store.board_action(action.clone())
    })
}
fn chat(store: BokiStore, id: String, label: &'static str) -> impl IntoElement {
    btn("team-source", label, false, move || {
        store.select_thread(&id);
        store.set_desktop_tab(DesktopTab::Chat)
    })
}

use byok_bot_collaboration::rules::{Answers, Proposal, Subject};
pub(super) fn inbox(store: BokiStore) -> impl IntoElement {
    dynamic(move || {
        let b = store.read(|s| s.board.clone());
        let mut panel = view().gap_3();
        if !b.inbox.is_empty() {
            panel = panel.child(section_heading(crate::ui::locale::l("Needs attention"), 2));
        }
        for entry in b.inbox {
            let kind = match entry.subject {
                Subject::Answer { .. } => crate::ui::locale::l("Answer"),
                Subject::ToolApproval { .. } => crate::ui::locale::l("Tool approval"),
                Subject::Failed { .. } => crate::ui::locale::l("Failed"),
                Subject::Question { .. } => crate::ui::locale::l("Question"),
                Subject::Card { .. } => crate::ui::locale::l("Decision"),
                Subject::Blocked { .. } => crate::ui::locale::l("Blocked"),
                _ => crate::ui::locale::l("Review"),
            };
            let mut actions = view()
                .flex_row()
                .gap_2()
                .items_center()
                .child(body_text(format!("@{} · {kind}", entry.bot)))
                .child(chat(
                    store,
                    entry.thread.to_string(),
                    crate::ui::locale::l("Open"),
                ));
            if matches!(
                entry.subject,
                Subject::Answer { .. } | Subject::Failed { .. }
            ) {
                actions = actions
                    .child(item(
                        store,
                        crate::ui::locale::l("Mark seen"),
                        Act::Acknowledge {
                            subject: entry.subject.clone(),
                            resolve: false,
                        },
                    ))
                    .child(item(
                        store,
                        crate::ui::locale::l("Resolve"),
                        Act::Acknowledge {
                            subject: entry.subject,
                            resolve: true,
                        },
                    ));
            }
            panel = panel.child(actions);
        }
        for question in b.questions {
            let id = question.id;
            let mut form = view().gap_2().child(body_text(question.text));
            match question.answers {
                Answers::Text => {
                    let input = signal(SharedString::default());
                    form = form
                        .child(field(
                            "team-answer",
                            crate::ui::locale::l("Answer"),
                            crate::ui::locale::l("Your reply"),
                            input,
                        ))
                        .child(btn(
                            "team-reply",
                            crate::ui::locale::l("Reply"),
                            true,
                            move || {
                                store.board_action(Act::Answer {
                                    question: id.clone(),
                                    answer: input.get_untracked().to_string(),
                                })
                            },
                        ));
                }
                Answers::Choice(choices) => {
                    for option in choices.options() {
                        form = form.child(item(
                            store,
                            option.label.clone(),
                            Act::Answer {
                                question: id.clone(),
                                answer: option.id.clone(),
                            },
                        ));
                        if let Some(s) = &option.consequence {
                            form = form.child(caption_text(s.clone()));
                        }
                    }
                }
            }
            panel = panel.child(form);
        }
        for card in b.cards {
            let decide = |approve| Act::Decide {
                card: card.id.clone(),
                shown: card.digest.clone(),
                approve,
            };
            if let Proposal::Action(a) = &card.proposal {
                panel = panel
                    .child(body_text(a.summary.clone()))
                    .child(caption_text(format!(
                        "{:?} · {:?} · {:?}",
                        card.about.thread, a.kind, a.target
                    )))
                    .child(body_text(a.draft.clone()))
                    .child(item(
                        store,
                        crate::ui::locale::l("Approve once"),
                        decide(true),
                    ));
            } else {
                panel = panel.child(body_text(format!("{:?}", card.proposal)));
            }
            panel = panel.child(item(store, crate::ui::locale::l("Reject"), decide(false)));
        }
        panel
    })
}
