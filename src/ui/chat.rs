//! The conversation: bubbles, the message box, the question Boki stops to ask, and what an empty
//! thread offers.

use dev_ui::composer_core::{ComposerPolicy, ComposerState};
use nsh_core::prelude::*;
use nsh_design::{
    ButtonSize, ButtonVariant, CardSize, CardVariant, ProgressSize, button, card, card_content,
    icon, progress, textarea_base,
};

use super::action::btn;
use super::i18n::tr;
use super::motion::PRESS;
use super::theme::is_compact_layout;
use super::typography::{READING, caption};

/// What the owner wrote, at the right in the brand's tint. `note` says only what the owner must
/// know: it is still going, or it did not go.
pub fn owner_bubble(
    body: impl IntoReactive<SharedString>,
    note: Memo<Option<SharedString>>,
) -> impl IntoElement {
    view()
        .app_class("items-end gap-1 pl-10")
        .child(text(body).selectable(true).app_class(format!(
            "max-w-full rounded-2xl bg-bubble-user px-3.5 py-2 text-bubble-user-foreground {READING}"
        )))
        .child(when(
            move || note.with(Option::is_some),
            move || caption(move || note.get().unwrap_or_default()),
        ))
}

/// The app's own remark in a conversation: a centered line.
pub fn remark(body: impl IntoReactive<SharedString>) -> impl IntoElement {
    view().app_class("items-center px-6 py-1").child(
        text(body)
            .selectable(true)
            .app_class("text-center text-xs text-muted-foreground"),
    )
}

/// The names a [`composer`] answers to in tests.
#[derive(Clone, Copy)]
pub struct ComposerIds {
    pub input: &'static str,
    pub send: &'static str,
    pub stop: &'static str,
}

/// What a [`composer`] writes and does.
pub struct Composer<S, C> {
    pub ids: ComposerIds,
    /// What it says while empty.
    pub placeholder: Memo<SharedString>,
    pub draft: Memo<SharedString>,
    /// Something goes along that may be sent without words.
    pub loaded: Memo<bool>,
    pub disabled: Memo<bool>,
    /// Something runs that Stop ends.
    pub running: Memo<bool>,
    pub on_change: C,
    pub on_send: S,
    pub on_stop: Box<dyn Fn()>,
    /// A key pressed in the field before it changes the text.
    pub on_key: Box<dyn Fn(&KeyEvent)>,
}

// Boki admits attachment-only and queued messages. Its host owns the attachment
// copy, thread and execution lifecycle (including mobile dictation).
const COMPOSER_POLICY: ComposerPolicy = ComposerPolicy {
    attachment_only: true,
    send_while_running: true,
    stop_when_blocked: false,
};

/// The message box: a wide rounded field under `along`, what goes with it; `lead` at its left foot, `tools` and the round button
/// that sends at its right. While Boki works, Stop stands beside it.
pub fn composer<S, C>(
    composer: Composer<S, C>,
    along: impl IntoElement,
    lead: impl IntoElement,
    tools: impl IntoElement,
) -> impl IntoElement
where
    S: Fn() + Clone + 'static,
    C: Fn(SharedString) + 'static,
{
    let Composer {
        ids,
        placeholder,
        draft,
        loaded,
        disabled,
        running,
        on_change,
        on_send,
        on_stop,
        on_key,
    } = composer;
    let compact = untracked(is_compact_layout);
    let eligibility = computed(move || ComposerState {
        has_text: draft.with(|d| !d.trim().is_empty()),
        has_ready_attachment: loaded.get(),
        // The host already blocks while copying/admitting attachments.
        all_attachments_ready: true,
        running: running.get(),
        blocked: disabled.get(),
        listening: false,
    });
    let can_send = computed(move || eligibility.get().can_send(COMPOSER_POLICY));
    let can_stop = computed(move || eligibility.get().can_stop(COMPOSER_POLICY));
    let submit = on_send.clone();
    let on_stop = std::rc::Rc::new(on_stop);
    let round = if compact {
        "size-11 rounded-2xl"
    } else {
        "rounded-xl"
    };
    // As high as the tallest button at the foot, which not every box has.
    let foot = if compact { "min-h-11" } else { "min-h-9" };
    view()
        .app_class(
            "rounded-3xl border border-border bg-card pb-2 shadow-[0_4px_20px_var(--shade)] focus-within:border-input",
        )
        .child(along)
        .child(
            view().on_key_down(move |e: &KeyEvent| on_key(e)).child(
                textarea_base()
                    .test_id(ids.input)
                    .frame("max-h-60 min-h-12 self-stretch bg-transparent px-4 pt-3.5 pb-1")
                    .accessibility_label(move || Some(placeholder.get()))
                    .placeholder(move || Some(placeholder.get()))
                    .submit_behavior(Some(if compact {
                        SubmitBehavior::Newline
                    } else {
                        SubmitBehavior::Submit
                    }))
                    .disabled(disabled)
                    .value(move || Some(draft.get()))
                    .on_change(move |next: &SharedString| on_change(next.clone()))
                    .on_submit(move |_: &SharedString| {
                        if can_send.get_untracked() {
                            submit();
                        }
                    }),
            ),
        )
        .child(
            view()
                .app_class(format!("{foot} flex-row items-center gap-1.5 pl-2.5 pr-2"))
                .child(
                    view()
                        .app_class("min-w-0 flex-1 flex-row items-center gap-1")
                        .child(lead),
                )
                .child(tools)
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
                            .disabled(move || !can_stop.get())
                            .on_press(move |_: &()| {
                                if can_stop.get_untracked() {
                                    stop();
                                }
                            })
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
                        .on_press(move |_: &()| {
                            if can_send.get_untracked() {
                                on_send();
                            }
                        })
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
