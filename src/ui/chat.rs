//! The conversation: bubbles, the message box, the question Boki stops to ask, and what an empty
//! thread offers.

use nsh_core::prelude::*;
use nsh_design::{
    ButtonSize, ButtonVariant, CardSize, CardVariant, ProgressSize, SeparatorOrientation, button,
    card, card_content, icon, progress, separator, textarea_base,
};

use super::action::btn;
use super::i18n::tr;
use super::motion::PRESS;
use super::theme::is_compact_layout;
use super::typography::{READING, caption};
use crate::store::MessageAuthor;

/// One message. The owner's stand at the right in the brand's tint, Boki's at the left in grey, and
/// the app's own remarks are a centered line. `note` says only what the owner must know: it is still
/// going, or it did not go.
pub fn bubble(
    author: Memo<MessageAuthor>,
    body: Memo<SharedString>,
    note: Memo<Option<SharedString>>,
) -> impl IntoElement {
    dynamic(move || {
        let author = author.get();
        untracked(move || {
            let el = match author {
                MessageAuthor::System => {
                    return view()
                        .app_class("items-center px-6 py-1")
                        .child(
                            text(body)
                                .selectable(true)
                                .app_class("text-center text-xs text-muted-foreground"),
                        )
                        .into_element();
                }
                MessageAuthor::Owner => view().app_class("items-end gap-1 pl-10").child(
                    text(body).selectable(true).app_class(format!(
                        "max-w-full rounded-2xl bg-bubble-user px-3.5 py-2 text-bubble-user-foreground {READING}"
                    )),
                ),
                MessageAuthor::Assistant => view().app_class("items-start gap-1 pr-10").child(
                    text(body).selectable(true).app_class(format!(
                        "max-w-full rounded-2xl bg-muted px-4 py-2.5 text-foreground {READING}"
                    )),
                ),
            };
            el.child(when(
                move || note.with(Option::is_some),
                move || caption(move || note.get().unwrap_or_default()),
            ))
            .into_element()
        })
    })
}

/// The names a [`composer`] answers to in tests.
#[derive(Clone, Copy)]
pub struct ComposerIds {
    pub input: &'static str,
    pub send: &'static str,
    pub stop: &'static str,
}

/// The message box: a wide rounded field, what runs at its left foot, and the round button that
/// sends. While Boki works, Stop stands beside it.
pub fn composer(
    ids: ComposerIds,
    draft: Signal<SharedString>,
    disabled: Memo<bool>,
    running: Memo<bool>,
    footer: impl IntoElement,
    on_send: impl Fn() + Clone + 'static,
    on_stop: impl Fn() + Clone + 'static,
) -> impl IntoElement {
    let compact = untracked(is_compact_layout);
    let can_send = computed(move || !disabled.get() && draft.with(|d| !d.trim().is_empty()));
    let submit = on_send.clone();
    let round = if compact {
        "size-11 rounded-2xl"
    } else {
        "rounded-xl"
    };
    view()
        .app_class("rounded-3xl border border-input bg-card pb-2 shadow-sm focus-within:border-muted-foreground")
        .child(
            textarea_base()
                .test_id(ids.input)
                .frame("max-h-60 min-h-12 self-stretch bg-transparent px-4 pt-3.5 pb-1")
                .accessibility_label(move || Some(tr("chat.placeholder")))
                .placeholder(move || Some(tr("chat.placeholder")))
                .submit_behavior(Some(if compact {
                    SubmitBehavior::Newline
                } else {
                    SubmitBehavior::Submit
                }))
                .disabled(disabled)
                .value(move || Some(draft.get()))
                .on_change(move |next: &SharedString| draft.set(next.clone()))
                .on_submit(move |_: &SharedString| {
                    if can_send.get_untracked() {
                        submit();
                    }
                }),
        )
        .child(
            view()
                .app_class("flex-row items-center gap-2 pl-4 pr-2")
                .child(view().app_class("min-w-0 flex-1 flex-row items-center gap-2").child(footer))
                .child(when(
                    move || running.get(),
                    move || {
                        let stop = on_stop.clone();
                        button()
                            .test_id(ids.stop)
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::IconSm)
                            .app_class(round)
                            .accessibility_label(move || Some(tr("chat.stop")))
                            .disabled(disabled)
                            .on_press(move |_: &()| stop())
                            .child(icon().name("square").size(12.0))
                    },
                ))
                .child(
                    button()
                        .test_id(ids.send)
                        .size(ButtonSize::IconSm)
                        .app_class(round)
                        .accessibility_label(move || Some(tr("chat.send")))
                        .disabled(move || !can_send.get())
                        .on_press(move |_: &()| on_send())
                        .child(icon().name("arrow-up").size(16.0)),
                ),
        )
}

/// One answer to an [`Approval`].
pub struct ApprovalAction {
    pub test_id: &'static str,
    pub label: Reactive<SharedString>,
    pub variant: ButtonVariant,
    pub on_press: Box<dyn Fn()>,
}

/// What Boki stops to ask.
pub struct Approval {
    pub test_id: &'static str,
    pub title: Reactive<SharedString>,
    pub target: SharedString,
    pub detail: SharedString,
    pub actions: Vec<ApprovalAction>,
    pub disabled: Memo<bool>,
}

/// A question that holds Boki until it is answered: what it wants to do, and the answers, the solid
/// one last.
pub fn approval_card(ask: Approval) -> impl IntoElement {
    let disabled = ask.disabled;
    let detail = ask.detail;
    card()
        .test_id(ask.test_id)
        .variant(CardVariant::Warning)
        .size(CardSize::Sm)
        .child(
            card_content().child(
                view()
                    .app_class("gap-3")
                    .child(
                        view()
                            .app_class("flex-row items-start gap-3")
                            .child(
                                view()
                                    .accessibility_elements_hidden(true)
                                    .app_class("pt-0.5")
                                    .child(
                                        icon().name("hand").size(18.0).icon_class("text-warning"),
                                    ),
                            )
                            .child(
                                view()
                                    .app_class("min-w-0 flex-1 gap-1")
                                    .child(
                                        text(ask.title)
                                            .role(AccessibilityRole::Header)
                                            .app_class("text-sm font-semibold text-foreground"),
                                    )
                                    .child(
                                        text(ask.target)
                                            .selectable(true)
                                            .app_class(format!("text-foreground {READING}")),
                                    )
                                    .when(!detail.is_empty(), |el| el.child(caption(detail))),
                            ),
                    )
                    .child(
                        view()
                            .app_class("flex-row flex-wrap items-center justify-end gap-2")
                            .children(ask.actions.into_iter().map(move |action| {
                                btn(
                                    action.test_id,
                                    action.label,
                                    action.variant,
                                    disabled,
                                    action.on_press,
                                )
                            })),
                    ),
            ),
        )
}

/// How far the running turn is: the step it is on, the count, and a thin bar.
pub fn turn_progress(
    test_id: &'static str,
    step: Memo<Option<SharedString>>,
    count: Memo<Option<(usize, usize)>>,
) -> impl IntoElement {
    view()
        .app_class("gap-1.5 px-1")
        .child(
            view()
                .app_class("flex-row items-center justify-between gap-3")
                .child(
                    text(move || step.get().unwrap_or_else(|| tr("status.working")))
                        .app_class("min-w-0 flex-1 text-xs text-muted-foreground line-clamp-1"),
                )
                .child(when(
                    move || count.with(Option::is_some),
                    move || {
                        caption(move || {
                            count
                                .get()
                                .map_or_else(SharedString::default, |(done, total)| {
                                    SharedString::from(format!("{done}/{total}"))
                                })
                        })
                    },
                )),
        )
        .child(when(
            move || count.with(Option::is_some),
            move || {
                progress()
                    .test_id(test_id)
                    .size(ProgressSize::Sm)
                    .value(move || {
                        count
                            .get()
                            .map(|(done, total)| done as f32 / total.max(1) as f32 * 100.0)
                    })
                    .accessibility_label(move || Some(tr("chat.progress")))
            },
        ))
}

const STARTERS: [&str; 6] = [
    "starter.1",
    "starter.2",
    "starter.3",
    "starter.4",
    "starter.5",
    "starter.6",
];

/// An empty thread: a few things to hand over. Choosing one writes it in the message box; it never
/// sends.
pub fn chat_empty(on_pick: impl Fn(SharedString) + Clone + 'static) -> impl IntoElement {
    let from = signal(0usize);
    view()
        .app_class("w-full max-w-xl gap-2 self-center")
        .child(
            view()
                .app_class("flex-row items-center justify-between pl-1")
                .child(caption(move || tr("chat.starters")))
                .child(
                    button()
                        .test_id("chat-more-starters")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_press(move |_: &()| from.set((from.get_untracked() + 3) % STARTERS.len()))
                        .child(icon().name("refresh-cw").size(12.0))
                        .child(text(move || tr("chat.more"))),
                ),
        )
        .children((0..3).map(move |at| {
            let key = computed(move || STARTERS[(from.get() + at) % STARTERS.len()]);
            let on_pick = on_pick.clone();
            nsh_base::button()
                .test_id("chat-starter")
                .accessibility_label(move || tr(key.get()))
                .app_class(format!(
                    "min-h-11 flex-row items-center gap-3 rounded-xl border border-border bg-card px-3.5 py-2.5 hover:bg-muted {PRESS} focus-visible:outline-2 focus-visible:outline-ring"
                ))
                .on_press(move || on_pick(tr(key.get_untracked())))
                .child(icon().name("sparkles").size(16.0).icon_class("text-muted-foreground"))
                .child(text(move || tr(key.get())).app_class("min-w-0 flex-1 text-sm text-foreground"))
        }))
}

/// A hairline between areas.
pub fn hairline() -> impl IntoElement {
    separator().orientation(SeparatorOrientation::Horizontal)
}
