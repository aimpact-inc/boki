//! A conversation on the desktop: what can be done with it over the messages, and the message box
//! with dictation and the bot's own suggestion for what to say next.

use nsh_core::prelude::*;
use nsh_design::{ButtonSize, ButtonVariant, button, icon};

use super::nav::{Editor, Nav, ProfileTab, bot_name, panel_btn, sidebar_btn};
use super::{apps, bots, general, reports, voice};
use crate::board::{BoardScope, TopicPostKind, split_reply};
use crate::conversation::{ChatIds, Conversation};
use crate::store::{
    BokiStore, DesktopTab, LocalAgent, MaintenanceLockState, MessageAuthor, MessageItem,
    MessageKey, PendingRequestStatus,
};
use crate::ui::{
    ComposerIds, MenuAction, bar, copy_icon, icon_btn, notice, pane_btn, plus_menu, primary_btn,
    quiet_btn, say, tr,
};

const IDS: ChatIds = ChatIds {
    messages: "desktop-message-list",
    approval: "desktop-approval-bar",
    approve_once: "desktop-approve-once",
    reject: "desktop-approve-reject",
    always_allow: "desktop-approve-always-allow",
    choice: "desktop-approve-choice",
    progress: "desktop-todo-progress",
    runtime: "desktop-runtime-chip",
    composer: ComposerIds {
        input: "desktop-composer-input",
        send: "desktop-send-btn",
        stop: "desktop-cancel-turn-btn",
    },
};

/// The same for the chat on the right, which shows at the same time.
const SIDE_IDS: ChatIds = ChatIds {
    messages: "side-message-list",
    approval: "side-approval-bar",
    approve_once: "side-approve-once",
    reject: "side-approve-reject",
    always_allow: "side-approve-always-allow",
    choice: "side-approve-choice",
    progress: "side-todo-progress",
    runtime: "side-runtime-chip",
    composer: ComposerIds {
        input: "side-composer-input",
        send: "side-send-btn",
        stop: "side-cancel-turn-btn",
    },
};

/// The main chat of the bot at hand, under its toolbar.
pub fn main_chat(nav: Nav) -> impl IntoElement {
    let at = computed(move || nav.store.read(|s| s.active_thread_id.clone()));
    let chat = conversation(nav, at, IDS);
    view()
        .test_id("desktop-chat-view")
        .flex_1()
        .child(toolbar(nav, chat))
        .child(chat_view(nav, at, chat, onboarding(nav.store)))
}

/// The chat `at` on the right, under a bar of its own.
pub fn side_chat(nav: Nav, at: Memo<SharedString>) -> impl IntoElement {
    chat_view(nav, at, conversation(nav, at, SIDE_IDS), view())
}

fn locked(store: BokiStore) -> Memo<bool> {
    computed(move || store.read(|s| s.maintenance_lock.blocks_mutations()))
}

fn conversation(nav: Nav, at: Memo<SharedString>, ids: ChatIds) -> Conversation {
    Conversation::new(nav.store, at, ids, false, locked(nav.store))
}

#[cfg(target_os = "macos")]
pub(super) fn task_attention(store: BokiStore, at: Memo<SharedString>) -> impl IntoElement {
    Conversation::new(store, at, SIDE_IDS, false, locked(store)).attention()
}

/// Messages and the message box, with `first` over it.
fn chat_view(
    nav: Nav,
    at: Memo<SharedString>,
    chat: Conversation,
    first: impl IntoElement,
) -> impl IntoElement {
    let store = nav.store;
    let locked = chat.held();
    let voice = voice::Voice::new(store, at);
    let next = Suggestion::new(store, at, chat, voice);
    view()
        .flex_1()
        .child(chat.messages(Some(std::rc::Rc::new(move |message, words| {
            message_foot(nav, message, words)
        }))))
        .child(
            view()
                .app_class("w-full max-w-3xl self-center gap-3 px-6 pb-5")
                .child(first)
                .child(when(
                    move || !at.with(|id| crate::managed::owns(id)),
                    move || {
                        view()
                            .child(latest_result(nav, at))
                            .child(updating(store, locked))
                            .child(chat.attention())
                            .child(next.pill(locked))
                            .child(
                                chat.composer(
                                    plus_menu(
                                        "composer-plus",
                                        "chat.add",
                                        move || locked.get(),
                                        vec![
                                            MenuAction::new(
                                                "composer-attach",
                                                "chat.attach",
                                                "paperclip",
                                                move || chat.attach(),
                                            ),
                                            MenuAction::new(
                                                "composer-tools",
                                                "chat.tools",
                                                "wrench",
                                                move || nav.open_profile(ProfileTab::Tools),
                                            ),
                                        ],
                                    ),
                                    view()
                                        .app_class("flex-row items-center gap-1")
                                        .child(bots::model_pick(nav, "bot-model", true))
                                        .child(voice.controls(locked)),
                                    move || {
                                        next.set_aside();
                                        voice.release(false);
                                    },
                                    move |e| {
                                        if matches!(e.key.as_ref(), "Tab" | "ArrowRight")
                                            && !locked.get_untracked()
                                        {
                                            next.accept();
                                        }
                                    },
                                ),
                            )
                    },
                )),
        )
}

fn toolbar(nav: Nav, chat: Conversation) -> impl IntoElement {
    let store = nav.store;
    let has_bot = computed(move || nav.active().is_some());
    bar()
        .test_id("conv-header")
        .child(sidebar_btn(nav))
        .child(
            view()
                .app_class("min-w-0 flex-1 flex-row items-center px-1")
                .child(chat.header()),
        )
        .child(icon_btn(
            "thread-new-start",
            "square-pen",
            "thread.new",
            move || nav.busy() || !has_bot.get(),
            move || {
                if let Some(bot) = untracked(|| nav.active()) {
                    nav.editor.set(Some(Editor::Thread(bot.id)));
                }
            },
        ))
        .child(when(
            // A report belongs to a chat: there must be one.
            move || store.read(|s| s.tray_ready && !s.active_thread_id.is_empty()),
            move || {
                pane_btn(
                    "report-library",
                    "files",
                    "reports.title",
                    computed(move || nav.reports.visible()),
                    move || {
                        nav.browser.set(false);
                        nav.profile.set(None);
                        nav.inspect.set(false);
                        nav.reports.toggle();
                    },
                )
            },
        ))
        .child(pane_btn(
            "browser-open",
            "globe",
            "browser.title",
            computed(move || nav.browser.get() && !nav.reports.visible()),
            move || {
                let shown = nav.browser.get_untracked() && !untracked(|| nav.reports.visible());
                nav.reports.hide();
                nav.profile.set(None);
                nav.browser.set(!shown);
            },
        ))
        .child(bots::chat_menu(nav))
        .child(panel_btn(nav))
}

/// Under an answer: copy it, keep it as a report or a document, and the reports made from it.
fn message_foot(
    _nav: Nav,
    message: Memo<Option<MessageItem>>,
    words: Memo<SharedString>,
) -> AnyElement {
    let key = computed(move || {
        message.with(|m| {
            m.as_ref()
                .map(|m| m.key.as_str().to_owned())
                .unwrap_or_default()
        })
    });
    view()
        .app_class("gap-2")
        .child(reports::chips(key))
        .child(
            view()
                .app_class("-ml-2 flex-row items-center")
                // These hold a state of their own, such as an open menu: it goes with the message.
                .child(dynamic(move || copy_icon("message-copy", words.get())))
                .child(reports::create_btn(message, words))
                .child({
                    #[cfg(target_os = "macos")]
                    if let Some(code) = _nav.code {
                        when(
                            move || super::code::tasks_ready(code),
                            move || {
                                let chief = message.with(|m| {
                                    m.as_ref().is_some_and(|m| {
                                        m.author == MessageAuthor::Assistant
                                            && _nav.board.with(|board| {
                                                board.agents.iter().any(|bot| {
                                                    bot.main == m.thread_id.as_ref()
                                                        && board.chiefs.iter().any(|chief| {
                                                            chief.bot_id.as_ref().is_some_and(
                                                                |id| id.as_str() == bot.id,
                                                            )
                                                        })
                                                })
                                            })
                                    })
                                });
                                icon_btn(
                                    "task-from-message",
                                    "list-checks",
                                    if chief {
                                        "code.fromChief"
                                    } else {
                                        "code.fromMessage"
                                    },
                                    false,
                                    move || {
                                        if let Some(m) = message.get_untracked() {
                                            let source = crate::tasks::Source::Message {
                                                thread: m.thread_id.to_string(),
                                                message: m.key.as_str().to_owned(),
                                            };
                                            _nav.tasks.compose(
                                                code,
                                                String::new(),
                                                words.get_untracked().to_string(),
                                                Some(source),
                                            );
                                        }
                                    },
                                )
                            },
                        )
                        .into_element()
                    } else {
                        view().into_element()
                    }
                    #[cfg(not(target_os = "macos"))]
                    view().into_element()
                })
                .child(dynamic(move || {
                    let identity = message.with(|m| {
                        m.as_ref().map(|m| {
                            serde_json::json!(["thread", m.thread_id.as_ref(), m.key.as_str()])
                                .to_string()
                        })
                    });
                    identity.map_or_else(
                        || view().into_element(),
                        |identity| apps::save_menu(identity, None, words.get()).into_element(),
                    )
                })),
        )
        .into_element()
}

/// The first thing to do in a new Boki: give it something to think with.
fn onboarding(store: BokiStore) -> impl IntoElement {
    let later = signal(false);
    when(
        move || {
            !later.get()
                && store.read(|s| {
                    s.tray_ready
                        && !s.looking_for_agents
                        && !s.agents.iter().any(LocalAgent::works_unchosen)
                        && !s.providers.iter().any(|p| p.enabled)
                        // The Host lists the computer itself, always active, as a default account.
                        && !s.accounts.iter().any(|a| a.active && !a.is_default)
                        && s.messages.is_empty()
                })
        },
        move || {
            view().test_id("onboarding").child(notice(
                "onboarding-notice",
                "sparkles",
                false,
                move || tr("onboarding.title"),
                view()
                    .app_class("flex-row flex-wrap items-center gap-1")
                    .child(quiet_btn(
                        "onboarding-later",
                        move || tr("onboarding.later"),
                        false,
                        move || later.set(true),
                    ))
                    .child(quiet_btn(
                        "onboarding-model",
                        move || tr("onboarding.key"),
                        false,
                        move || store.set_desktop_tab(DesktopTab::Providers),
                    ))
                    .child(primary_btn(
                        "onboarding-accounts",
                        move || tr("accounts.signIn"),
                        false,
                        move || store.set_desktop_tab(DesktopTab::Accounts),
                    )),
            ))
        },
    )
}

/// The newest result in the channels this bot sums up. It shows at once, before the bot gets to it.
fn latest_result(nav: Nav, at: Memo<SharedString>) -> impl IntoElement {
    let latest = computed(move || {
        let thread = at.get();
        nav.board.with(|board| {
            let bot = board.agents.iter().find(|a| a.main == thread.as_ref())?;
            let (topic, post) = board
                .topics
                .iter()
                .filter(|topic| {
                    !topic.archived
                        && board.chiefs.iter().any(|chief| {
                            chief
                                .bot_id
                                .as_ref()
                                .is_some_and(|id| id.as_str() == bot.id)
                                && match &chief.scope {
                                    BoardScope::Global => true,
                                    BoardScope::Channel { channel_id } => {
                                        channel_id == &topic.channel_id
                                    }
                                }
                        })
                })
                .filter_map(|topic| {
                    board
                        .posts
                        .iter()
                        .filter(|p| {
                            p.topic_id == topic.id
                                && p.delivered
                                && p.kind == TopicPostKind::Synthesis
                        })
                        .max_by_key(|p| p.seq)
                        .map(|p| (topic, p))
                })
                .max_by_key(|(_, p)| p.at)?;
            Some((
                topic.id.clone(),
                SharedString::from(format!(
                    "{}: {}",
                    bot_name(board, &post.author),
                    topic.title
                )),
            ))
        })
    });
    when(
        move || latest.with(Option::is_some),
        move || {
            notice(
                "chief-latest-report",
                "hash",
                false,
                move || latest.with(|l| l.as_ref().map(|l| l.1.clone()).unwrap_or_default()),
                quiet_btn(
                    "chief-report-source",
                    move || tr("action.open"),
                    false,
                    move || {
                        if let Some((topic, _)) = latest.get_untracked() {
                            nav.open_topic(&topic);
                        }
                    },
                ),
            )
        },
    )
}

fn updating(store: BokiStore, locked: Memo<bool>) -> impl IntoElement {
    let failed =
        move || store.read(|s| matches!(s.maintenance_lock, MaintenanceLockState::Failed { .. }));
    when(
        move || locked.get() || failed(),
        move || {
            notice(
                "desktop-maintenance-banner",
                "download",
                false,
                move || {
                    if locked.get() {
                        return tr("chat.locked");
                    }
                    store.read(|s| match &s.maintenance_lock {
                        MaintenanceLockState::Failed { message } => say(message),
                        _ => tr("chat.locked"),
                    })
                },
                when(failed, move || {
                    quiet_btn(
                        "desktop-update-dismiss",
                        move || tr("action.dismiss"),
                        false,
                        move || store.set_maintenance_lock(MaintenanceLockState::Unlocked),
                    )
                }),
            )
        },
    )
}

/// What the bot thinks the owner may want to say next.
#[derive(Clone, Copy)]
struct Suggestion {
    chat: Conversation,
    voice: voice::Voice,
    latest: Memo<Option<MessageKey>>,
    /// The answer whose suggestion was used or written over.
    done: Signal<Option<MessageKey>>,
    offered: Memo<Option<SharedString>>,
}

impl Suggestion {
    fn new(
        store: BokiStore,
        at: Memo<SharedString>,
        chat: Conversation,
        voice: voice::Voice,
    ) -> Self {
        let done = signal(None::<MessageKey>);
        let answer = computed(move || {
            let at = at.get();
            store.read(|s| {
                let index = s.messages.index(&at);
                let last = s.messages.get(index.last()?.0)?;
                (last.author == MessageAuthor::Assistant)
                    .then(|| (last.key.clone(), last.text.clone()))
            })
        });
        let latest = computed(move || answer.with(|a| a.as_ref().map(|a| a.0.clone())));
        let offered = computed(move || {
            if voice.listening()
                || !general::suggests()
                || !chat.draft().with(|d| d.is_empty())
                || done.get() == latest.get()
            {
                return None;
            }
            let at = at.get();
            let on_the_way = store.read(|s| {
                s.pending_requests.iter().any(|r| {
                    r.thread_id == at
                        && matches!(
                            r.status,
                            PendingRequestStatus::InFlight | PendingRequestStatus::Retrying
                        )
                })
            });
            if on_the_way {
                return None;
            }
            answer.with(|a| {
                split_reply(&a.as_ref()?.1)
                    .1
                    .map(|s| SharedString::from(s.to_owned()))
            })
        });
        Self {
            chat,
            voice,
            latest,
            done,
            offered,
        }
    }

    fn set_aside(self) {
        self.done.set(self.latest.get_untracked());
    }

    fn accept(self) {
        if let Some(words) = self.offered.get_untracked() {
            self.set_aside();
            self.voice.release(false);
            self.chat.write(words);
        }
    }

    /// The suggestion over the message box; a press or Tab writes it there.
    fn pill(self, locked: Memo<bool>) -> impl IntoElement {
        when(
            move || self.offered.with(Option::is_some),
            move || {
                view().app_class("flex-row pb-2").child(
                    button()
                        .test_id("accept-next-prompt")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .app_class("min-w-0 shrink rounded-full")
                        .disabled(locked)
                        .on_press(move |_: &()| self.accept())
                        .child(
                            text(move || self.offered.get().unwrap_or_default())
                                .app_class("min-w-0 shrink line-clamp-1"),
                        )
                        .child(icon().name("corner-down-left").size(12.0)),
                )
            },
        )
    }
}
