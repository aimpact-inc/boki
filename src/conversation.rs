//! One conversation as both layouts draw it: Boki's state at the top, the messages, what the turn
//! is doing, the question it stops at, and the message box.

use std::path::PathBuf;
use std::rc::Rc;

use nsh_core::file_dialog::FileDialog;
use nsh_core::prelude::*;
use nsh_core::time::unix_ms;
use nsh_design::{ButtonVariant, TagVariant, tag, toast_error};

use crate::corgi::{corgi_indicator, needs_you_reason_slug, thread_status_slug};
use crate::store::{
    ApprovalChoice, BokiState, BokiStore, MessageAuthor, MessageItem, PendingApproval,
    PendingRequestStatus, ThreadKind, ThreadStatus, ThreadSummary,
};
use crate::trf;
use crate::ui::nav::{peer_face, still_face};
use crate::ui::{
    Approval, ApprovalAction, Composer, ComposerIds, PlainLines, approval_card, chat_empty,
    composer, owner_bubble, prose, remark, say, tr, turn_progress,
};

/// What a layout puts under a bot's message, given the message and its words.
pub type MessageFoot = Rc<dyn Fn(Memo<Option<MessageItem>>, Memo<SharedString>) -> AnyElement>;

/// The name of a conversation: the bot's for its main one, what the owner called it otherwise.
pub fn thread_name(state: &BokiState, thread: &ThreadSummary) -> SharedString {
    if thread.kind == ThreadKind::Main {
        state.speaker(&thread.id)
    } else {
        say(&thread.title)
    }
}

/// A bot's words without the note for the message box that may end them.
fn spoken(raw: &SharedString) -> SharedString {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    if let (words, Some(_)) = crate::board::split_reply(raw) {
        return words.to_owned().into();
    }
    raw.clone()
}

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
    draft: Memo<SharedString>,
    thread: Memo<Option<ThreadSummary>>,
    name: Memo<SharedString>,
    /// The bot the thread belongs to.
    bot: Memo<SharedString>,
    /// Where the thread's messages are, and their keys.
    messages: Memo<Rc<Vec<(usize, SharedString)>>>,
    greeting: Memo<Option<SharedString>>,
    approval: Memo<Option<PendingApproval>>,
    /// The turn Stop would end: `(thread, turn)`.
    turn: Memo<Option<(SharedString, SharedString)>>,
    /// Nothing may be sent or decided now.
    held: Memo<bool>,
    /// The files that go with the draft.
    files: Memo<Vec<PathBuf>>,
    /// The files are on their way to the bot, and the words wait for them.
    copying: Signal<bool>,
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
        let name = computed(move || {
            store.read(|s| {
                s.threads
                    .iter()
                    .find(|t| t.id == s.active_thread_id)
                    .map_or_else(|| "Boki".into(), |t| thread_name(s, t))
            })
        });
        let bot = computed(move || store.read(|s| s.bot_of(&s.active_thread_id)));
        let messages = computed(move || store.read(|s| s.messages.index(&s.active_thread_id)));
        let draft = computed(move || {
            store.read(|s| {
                s.drafts
                    .get(&s.active_thread_id)
                    .cloned()
                    .unwrap_or_default()
            })
        });
        let files = computed(move || {
            store
                .read(|s| s.attached.get(&s.active_thread_id).cloned())
                .unwrap_or_default()
        });
        let approval =
            computed(move || store.read(|s| s.pending_approvals.get(&s.active_thread_id).cloned()));
        let greeting = computed(move || {
            if held.get() || approval.with(Option::is_some) || !messages.with(|m| m.is_empty()) {
                return None;
            }
            thread.with(|t| {
                t.as_ref()
                    .filter(|t| t.status == ThreadStatus::Idle)
                    .map(|t| t.id.clone())
            })
        });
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
            draft,
            thread,
            name,
            bot,
            messages,
            greeting,
            approval,
            turn,
            held,
            files,
            copying: signal(false),
        }
    }

    pub fn draft(self) -> Memo<SharedString> {
        self.draft
    }

    pub fn held(self) -> Memo<bool> {
        self.held
    }

    /// Writes `text` in the message box of the thread shown now.
    pub fn write(self, text: SharedString) {
        self.store.update(|s| {
            s.drafts.insert(s.active_thread_id.clone(), text);
        });
    }

    /// Lets the owner pick files that go with the draft.
    pub fn attach(self) {
        let thread = self.store.read_untracked(|s| s.active_thread_id.clone());
        let picked = FileDialog::new().open_files();
        spawn(async move {
            if let Ok(paths) = picked.await {
                self.store.update(|s| {
                    let files = s.attached.entry(thread).or_default();
                    for path in paths {
                        if !files.contains(&path) {
                            files.push(path);
                        }
                    }
                });
            }
        });
    }

    /// The files that go with the draft, each with a way to leave it out.
    fn along(self) -> impl IntoElement {
        let files = self.files;
        when(
            move || files.with(|f| !f.is_empty()),
            move || {
                view()
                    .test_id("composer-files")
                    .app_class("flex-row flex-wrap gap-1.5 px-3 pt-3")
                    .child(each(
                        files,
                        |path: &PathBuf| path.display().to_string(),
                        move |path, _| {
                            let name = computed(move || {
                                path.with(|p| {
                                    SharedString::from(
                                        p.file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                            .unwrap_or_default(),
                                    )
                                })
                            });
                            tag()
                                .variant(TagVariant::Outline)
                                .icon("paperclip")
                                .closable(true)
                                .close_label(move || Some(tr("chat.leaveOut")))
                                .close_test_id("composer-file-remove")
                                .disabled(self.copying)
                                .on_close(move |_: &()| {
                                    let path = path.get_untracked();
                                    self.store.update(|s| {
                                        if let Some(files) = s.attached.get_mut(&s.active_thread_id)
                                        {
                                            files.retain(|f| *f != path);
                                        }
                                    });
                                })
                                .child(text(name).app_class("max-w-56 line-clamp-1"))
                        },
                    ))
            },
        )
    }

    fn send(self) {
        let store = self.store;
        let thread = store.read_untracked(|s| s.active_thread_id.clone());
        let words = self.draft.get_untracked();
        let files = self.files.get_untracked();
        if files.is_empty() {
            self.deliver(&thread, &words);
            return;
        }
        let (kept, paths) = tokio::sync::oneshot::channel();
        self.copying.set(true);
        store.keep_files(thread.to_string(), files, kept);
        spawn(async move {
            let paths = paths.await;
            self.copying.set(false);
            match paths {
                Ok(Ok(paths)) => {
                    let along = trf!("chat.withFiles", files = paths.join(", "));
                    let words = words.trim();
                    let gap = if words.is_empty() { "" } else { "\n\n" };
                    self.deliver(&thread, &format!("{words}{gap}{along}"));
                }
                Ok(Err(err)) => {
                    toast_error(say(&err));
                }
                Err(_) => {
                    toast_error(tr("chat.filesFailed"));
                }
            }
        });
    }

    fn deliver(self, thread: &SharedString, body: &str) {
        match self
            .store
            .send_owner_message(thread, body, unix_ms() as u64, self.mobile)
        {
            Ok(_) => self.store.update(|s| {
                s.drafts.remove(thread);
                s.attached.remove(thread);
            }),
            Err(err) => {
                toast_error(say(&err));
            }
        }
    }

    /// The bot's face, the thread's name, and its state.
    pub fn header(self) -> impl IntoElement {
        let thread = self.thread;
        corgi_indicator()
            .bot(self.bot)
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
            .greeting(move || self.greeting.with(Option::is_some))
            .status_text(self.name)
    }

    /// The messages, newest at the foot; ideas for a first one while there is none.
    pub fn messages(self, foot: Option<MessageFoot>) -> impl IntoElement {
        let empty = computed(move || self.messages.with(|m| m.is_empty()));
        dynamic(move || {
            if empty.get() {
                untracked(|| self.first_message().into_element())
            } else {
                let foot = foot.clone();
                untracked(|| self.message_list(foot).into_element())
            }
        })
    }

    fn first_message(self) -> impl IntoElement {
        let side = if self.mobile { 88.0 } else { 112.0 };
        let peer = peer_face(self.bot);
        scroll()
            .keyboard_taps(KeyboardTaps::Handled)
            .app_class("flex-1")
            .child(
                view()
                    .app_class("w-full max-w-3xl self-center gap-6 px-6 py-4")
                    .child(dynamic(move || {
                        self.greeting.with(Option::is_some).then(|| match peer.get() {
                            Some(family) => still_face(family, side)
                                .test_id("bot-greeting-face")
                                .app_class("self-center")
                                .into_element(),
                            None => untracked(|| crate::corgi::pet_boki(side).into_element()),
                        })
                    }))
                    .child(text(move || tr("chat.hello")).app_class(if self.mobile {
                        "text-center font-(family-name:--font-serif) text-2xl font-semibold text-foreground"
                    } else {
                        "text-center font-(family-name:--font-serif) text-3xl font-semibold text-foreground"
                    }))
                    .child(chat_empty(move |idea| self.write(idea))),
            )
    }

    fn message_list(self, foot: Option<MessageFoot>) -> impl IntoElement {
        let messages = self.messages;
        let store = self.store;
        let seen = stored(PlainLines::default());
        // The index stays small while an answer grows: only the rows shown need their words.
        list(
            move || messages.with(|m| m.len()),
            move |at| {
                let foot = foot.clone();
                let message = computed(move || {
                    messages.with(|list| {
                        let (index, key) = list.get(at.index())?;
                        store.read(|s| {
                            s.messages
                                .get(*index)
                                .filter(|m| m.key.0 == *key && m.thread_id == s.active_thread_id)
                                .cloned()
                        })
                    })
                });
                view()
                    .app_class("w-full max-w-3xl self-center px-6")
                    .child(self.message(message, foot, seen))
            },
        )
        .test_id(self.ids.messages)
        .keyboard_taps(KeyboardTaps::Handled)
        .key_at(move |i| messages.with(|list| list[i].1.clone()))
        .estimated_item_size(px(72.0))
        .row_gap(px(16.0))
        .content_padding_y(px(20.0))
        .follow_end(Some(px(120.0)))
        .flex_1()
    }

    /// A row the list recycles takes the next message's words in place; it is built anew only for
    /// another author.
    fn message(
        self,
        message: Memo<Option<MessageItem>>,
        foot: Option<MessageFoot>,
        seen: Stored<PlainLines>,
    ) -> impl IntoElement {
        let author = computed(move || message.with(|m| m.as_ref().map(|m| m.author)));
        let words = computed(move || {
            message.with(|m| match m {
                Some(m) if m.author == MessageAuthor::Assistant => spoken(&m.text),
                Some(m) if m.author == MessageAuthor::System => say(&m.text),
                Some(m) => m.text.clone(),
                None => SharedString::default(),
            })
        });
        dynamic(move || {
            let foot = foot.clone();
            match author.get() {
                None => view().into_element(),
                Some(MessageAuthor::Owner) => {
                    owner_bubble(move || words.get(), self.delivery(message)).into_element()
                }
                Some(MessageAuthor::System) => remark(move || words.get()).into_element(),
                Some(MessageAuthor::Assistant) => view()
                    .app_class("gap-1.5")
                    .child(prose(move || words.get(), Some(seen)))
                    .child(foot.map(|foot| foot(message, words)))
                    .into_element(),
            }
        })
    }

    /// What the owner must know about a message of theirs: it is still going, or did not go.
    fn delivery(self, message: Memo<Option<MessageItem>>) -> Memo<Option<SharedString>> {
        let store = self.store;
        let key = computed(move || message.with(|m| m.as_ref().map(|m| m.key.clone())));
        computed(move || {
            let key = key.get()?;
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
        })
    }

    /// What stands over the message box: the running turn's steps, or its question.
    pub fn attention(self) -> impl IntoElement {
        let store = self.store;
        let count = computed(move || {
            let turn = self.turn.get()?.1;
            store.progress.with(|p| {
                p.todos_by_turn
                    .iter()
                    .find(|(id, _)| id.0 == turn)
                    .map(|(_, items)| (items.iter().filter(|i| i.done).count(), items.len()))
                    .filter(|(_, total)| *total > 0)
            })
        });
        let step = computed(move || {
            let turn = self.turn.get()?.1;
            store.progress.with(|p| {
                p.live_steps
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

    /// The message box. `edited` hears the owner write or send, `on_key` a key before it writes.
    pub fn composer(
        self,
        lead: impl IntoElement,
        tools: impl IntoElement,
        edited: impl Fn() + Clone + 'static,
        on_key: impl Fn(&KeyEvent) + 'static,
    ) -> impl IntoElement {
        let store = self.store;
        let turn = self.turn;
        let typed = edited.clone();
        composer(
            Composer {
                ids: self.ids.composer,
                placeholder: computed(move || {
                    let name = store.read(|s| s.speaker(&s.active_thread_id));
                    trf!("chat.placeholder", name = name)
                }),
                draft: self.draft,
                loaded: computed(move || self.files.with(|f| !f.is_empty())),
                disabled: computed(move || {
                    self.held.get() || self.copying.get() || self.thread.with(Option::is_none)
                }),
                running: computed(move || turn.with(Option::is_some)),
                on_change: move |next| {
                    typed();
                    self.write(next);
                },
                on_send: move || {
                    edited();
                    self.send();
                },
                on_stop: Box::new(move || {
                    if let Some((thread, turn)) = turn.get_untracked() {
                        store.cancel_turn(&thread, &turn);
                    }
                }),
                on_key: Box::new(on_key),
            },
            self.along(),
            lead,
            tools,
        )
    }
}
