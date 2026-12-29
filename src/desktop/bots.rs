//! Bots: their rows, what can be done with one, the forms that make them, what they remember, and
//! their chats beside the main pane.

use byok_bot_collaboration::rules::{Choice, Standing};
use nsh_core::prelude::*;
use nsh_design::{
    dialog, dialog_body, dialog_footer, dialog_header, dialog_title, scroll_area, toast_error,
};

use super::nav::{Editor, Nav, new_id};
use super::{chat, thread_row};
use crate::board::{Agent, BoardAction, Control, LeadModel, ThreadOp};
use crate::store::{BokiStore, DesktopTab, LocalAgent, ProviderKeyState};
use crate::trf;
use crate::ui::{
    Line, MenuAction, Pick, bar, bar_title, caption, confirm, form_dialog, form_field, held_dialog,
    icon_btn, label, line_row, pick_btn, primary_btn, quiet_btn, row_menu, say, service_name,
    text_area, text_input, thread_line, tr, waiting_count,
};

/// A bot in the sidebar: its face, its name, and what it is doing.
pub fn bot_row(nav: Nav, bot: Memo<Option<Agent>>) -> impl IntoElement {
    let store = nav.store;
    let name = computed(move || {
        bot.with(|b| SharedString::from(b.as_ref().map(|b| b.name.clone()).unwrap_or_default()))
    });
    let id = computed(move || {
        bot.with(|b| {
            b.as_ref()
                .map(|b| SharedString::from(b.id.clone()))
                .unwrap_or_default()
        })
    });
    let thread = computed(move || {
        let main = bot.with(|b| b.as_ref().map(|b| b.main.clone()))?;
        store.read(|s| s.threads.iter().find(|t| t.id.as_ref() == main).cloned())
    });
    let selected = computed(move || {
        store.read(|s| s.desktop_tab == DesktopTab::Chat)
            && bot.with(|b| {
                b.as_ref()
                    .is_some_and(|b| nav.active().is_some_and(|a| a.id == b.id))
            })
    });
    let waiting = computed(move || {
        bot.with(|b| {
            b.as_ref().map_or(0, |b| {
                nav.board.with(|board| {
                    board
                        .inbox
                        .iter()
                        .filter(|i| i.bot.as_str() == b.id)
                        .count()
                })
            })
        })
    });
    let line = thread_line(thread, name, selected);
    let paused = computed(move || {
        bot.with(|b| {
            b.as_ref()
                .is_some_and(|b| b.standing == Standing::Suspended)
        })
    });
    let line = Line {
        detail: computed(move || {
            if paused.get() {
                tr("bots.paused")
            } else {
                line.detail.get()
            }
        }),
        unread: computed(move || line.unread.get() || waiting.get() > 0),
        ..line
    };
    line_row(
        "conv-bot",
        line,
        false,
        crate::ui::nav::bot_face(id, false, Some((line.unread, waiting))),
        waiting_count(waiting),
        move || {
            if let Some(main) = bot.with_untracked(|b| b.as_ref().map(|b| b.main.clone())) {
                nav.open_chat(&main);
            }
        },
    )
}

/// What a bot can think with: a model with a key, or an agent of this computer.
struct Model {
    id: String,
    name: SharedString,
    label: SharedString,
    task_only: bool,
    /// It can answer in the chat itself.
    chats: bool,
    /// It can work on tasks.
    works: bool,
}

/// Which model answers for the bot of this chat, and which ones do its other work.
pub fn model_pick(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    dynamic(move || {
        let Some(bot) = nav.active() else {
            return view().into_element();
        };
        let models = store.read(|s| {
            let keyed = s.providers.iter().map(|p| Model {
                id: p.name.to_string(),
                name: p.name.clone(),
                label: format!("{} · {}", p.name, p.model).into(),
                task_only: false,
                chats: p.key_state != ProviderKeyState::Missing,
                works: p.key_state != ProviderKeyState::Missing,
            });
            let local = s
                .agents
                .iter()
                .filter(|a| a.state != crate::store::AgentState::DetectedOnly)
                .map(|a| Model {
                    id: a.choice(),
                    name: service_name(&a.id),
                    label: service_name(&a.id),
                    task_only: !a.can_lead(),
                    chats: a.refusal(true).is_none(),
                    works: a.refusal(false).is_none(),
                });
            keyed.chain(local).collect::<Vec<_>>()
        });
        let (model, worker, tasks, summaries, chief) = nav.board.with(|b| {
            let leads = b
                .chiefs
                .iter()
                .any(|c| c.bot_id.as_ref().is_some_and(|id| id.as_str() == bot.id));
            (
                b.automation.models.get(&bot.id).cloned(),
                b.automation.task_models.get(&bot.id).cloned(),
                b.automation.specialist_models.get(&bot.id).cloned(),
                b.automation.lead_models.get(&bot.id).cloned(),
                leads.then(|| b.automation.chief_models.get(&bot.id).cloned()),
            )
        });
        let title = model.clone().map_or_else(
            || {
                store.read(|s| {
                    if !s.providers.is_empty() {
                        return tr("bots.defaultModel");
                    }
                    s.agents.iter().find(|a| a.works_unchosen()).map_or_else(
                        || tr("bots.defaultModel"),
                        |a| crate::trf!("agents.auto", name = service_name(&a.id)),
                    )
                })
            },
            |m| {
                let known = models.iter().find(|p| p.id == m);
                known.map_or_else(
                    || service_name(LocalAgent::chosen(&m).unwrap_or(&m)),
                    |p| p.name.clone(),
                )
            },
        );
        let choices = |now: Option<String>,
                       first: SharedString,
                       for_task: bool,
                       set: fn(String, Option<String>) -> Control| {
            let id = bot.id.clone();
            let mut picks = vec![Pick::choice(first, now.is_none(), move || {
                nav.manage(set(id.clone(), None));
            })];
            picks.extend(models.iter().filter(|p| for_task || !p.task_only).map(|p| {
                let (id, name) = (bot.id.clone(), p.id.clone());
                Pick::choice(
                    p.label.clone(),
                    now.as_deref() == Some(p.id.as_str()),
                    move || nav.manage(set(id.clone(), Some(name.clone()))),
                )
                .disabled(if for_task { !p.works } else { !p.chats })
            }));
            picks
        };
        let mut picks = choices(model, tr("bots.defaultModel"), false, |bot, provider| {
            Control::Model { bot, provider }
        });
        picks.push(Pick::More {
            id: "bot-task-executor",
            label: tr("bots.taskExecutor"),
            picks: choices(worker, tr("bots.autoDelegate"), true, |bot, provider| {
                Control::TaskModel { bot, provider }
            }),
        });
        picks.push(Pick::More {
            id: "bot-model-tasks",
            label: tr("bots.modelTasks"),
            picks: choices(tasks, tr("bots.sameModel"), false, |bot, provider| {
                Control::SpecialistModel { bot, provider }
            }),
        });
        // The same models, each with a brief way of summing up.
        let id = bot.id.clone();
        let mut leads = vec![Pick::choice(
            tr("bots.sameModel"),
            summaries.is_none(),
            move || {
                nav.manage(Control::LeadModel {
                    bot: id.clone(),
                    choice: None,
                });
            },
        )];
        for p in models.iter().filter(|p| !p.task_only) {
            for low_effort in [false, true] {
                let choice = LeadModel {
                    provider: p.id.clone(),
                    low_effort,
                };
                let model = p.label.clone();
                let id = bot.id.clone();
                leads.push(
                    Pick::choice(
                        if low_effort {
                            trf!("bots.modelBrief", model = model)
                        } else {
                            model
                        },
                        summaries.as_ref() == Some(&choice),
                        move || {
                            nav.manage(Control::LeadModel {
                                bot: id.clone(),
                                choice: Some(choice.clone()),
                            });
                        },
                    )
                    .disabled(!p.chats),
                );
            }
        }
        picks.push(Pick::More {
            id: "bot-model-summaries",
            label: tr("bots.modelSummaries"),
            picks: leads,
        });
        if let Some(now) = chief {
            picks.push(Pick::More {
                id: "bot-model-updates",
                label: tr("bots.modelUpdates"),
                picks: choices(now, tr("bots.sameModel"), false, |bot, provider| {
                    Control::ChiefModel { bot, provider }
                }),
            });
        }
        picks.push(Pick::link("bots.models", move || {
            store.set_desktop_tab(DesktopTab::Providers);
        }));
        pick_btn("bot-model", true, title, picks).into_element()
    })
}

/// Everything else about this chat and its bot.
pub fn chat_menu(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    let remembering = signal(None::<String>);
    let renaming = signal(None::<String>);
    let title = signal(SharedString::default());
    let rename_open = signal(false);
    view()
        .child(dynamic(move || {
            let Some(bot) = nav.active() else {
                return view().into_element();
            };
            let thread = store.read(|s| s.active_thread_id.to_string());
            let info = nav.board.with(|b| b.thread_info.get(&thread).cloned());
            let main = thread == bot.main;
            let held = move || nav.busy();
            let on_thread = |op: ThreadOp| {
                let thread = thread.clone();
                move || {
                    nav.manage(Control::Thread {
                        thread: thread.clone(),
                        op: op.clone(),
                    });
                }
            };
            let mut actions = Vec::new();
            if let Some(info) = info {
                if let Some(turn) = info.last {
                    actions.push(MenuAction::new(
                        "thread-read",
                        "thread.read",
                        "check",
                        on_thread(ThreadOp::Read(turn)),
                    ));
                }
                if let Some(turn) = info.review {
                    for (id, key, icon, choice) in [
                        ("review-later", "thread.later", "clock", Choice::Later),
                        ("review-park", "thread.park", "inbox", Choice::Park),
                        ("review-resume", "thread.resume", "play", Choice::Resume),
                        ("review-close", "thread.done", "check-check", Choice::Close),
                    ] {
                        actions.push(MenuAction::new(
                            id,
                            key,
                            icon,
                            on_thread(ThreadOp::Review(turn.clone(), choice)),
                        ));
                    }
                }
                if main {
                    let clear = on_thread(ThreadOp::Clear);
                    let clear = std::rc::Rc::new(clear);
                    actions.push(MenuAction::new(
                        "thread-clear",
                        "thread.clear",
                        "eraser",
                        move || {
                            let clear = clear.clone();
                            confirm(
                                tr("thread.clearAsk"),
                                Some(tr("thread.clearNote")),
                                tr("thread.clearDo"),
                                move || clear(),
                            );
                        },
                    ));
                } else {
                    let id = thread.clone();
                    actions.push(MenuAction::new(
                        "thread-rename",
                        "thread.rename",
                        "pencil",
                        move || {
                            title.set(store.read_untracked(|s| {
                                s.threads
                                    .iter()
                                    .find(|t| t.id.as_ref() == id)
                                    .map(|t| t.title.clone())
                                    .unwrap_or_default()
                            }));
                            renaming.set(Some(id.clone()));
                            rename_open.set(true);
                        },
                    ));
                    actions.push(if info.open {
                        MenuAction::new(
                            "thread-close",
                            "thread.close",
                            "archive",
                            on_thread(ThreadOp::Close),
                        )
                    } else {
                        MenuAction::new(
                            "thread-reopen",
                            "thread.reopen",
                            "rotate-ccw",
                            on_thread(ThreadOp::Reopen),
                        )
                    });
                }
            }
            let (remembers, edits, rests, leaves) =
                (bot.id.clone(), bot.clone(), bot.id.clone(), bot.clone());
            let paused = bot.standing == Standing::Suspended;
            actions.push(MenuAction::new(
                "bot-memory",
                "bots.memory",
                "book-open",
                move || {
                    remembering.set(Some(remembers.clone()));
                    store.read_memory(remembers.clone(), String::new());
                },
            ));
            actions.push(MenuAction::new(
                "bot-schedule",
                "bots.schedule",
                "calendar-clock",
                move || store.set_desktop_tab(DesktopTab::Automation),
            ));
            actions.push(MenuAction::new(
                "bot-edit",
                "bots.edit",
                "settings-2",
                move || {
                    nav.editor.set(Some(Editor::Bot(Some(edits.clone()))));
                },
            ));
            actions.push(MenuAction::new(
                "bot-pause",
                if paused { "bots.resume" } else { "bots.pause" },
                if paused { "play" } else { "pause" },
                move || {
                    nav.act(BoardAction::Standing {
                        id: rests.clone(),
                        standing: if paused {
                            Standing::Active
                        } else {
                            Standing::Suspended
                        },
                    });
                },
            ));
            actions.push(
                MenuAction::new("bot-archive", "bots.archive", "archive", move || {
                    let id = leaves.id.clone();
                    confirm(
                        trf!("bots.archiveAsk", name = &leaves.name),
                        Some(tr("bots.archiveNote")),
                        tr("bots.archiveDo"),
                        move || {
                            nav.leaving.set(Some(id.clone()));
                            nav.act(BoardAction::Standing {
                                id: id.clone(),
                                standing: Standing::Archived,
                            });
                        },
                    );
                })
                .destructive(),
            );
            let actions = actions
                .into_iter()
                .map(|action| match action.id() {
                    "bot-memory" | "bot-schedule" => action,
                    _ => action.disabled(held),
                })
                .collect();
            row_menu("thread-menu", move || tr("action.more"), actions).into_element()
        }))
        .child(memory_dialog(store, remembering))
        .child(form_dialog(
            "rename-dialog",
            "thread.renameTitle",
            rename_open,
            ("apply-change", "action.save"),
            move || nav.busy() || title.with(|t| t.trim().is_empty()),
            move || {
                if let Some(thread) = renaming.get_untracked() {
                    nav.manage(Control::Thread {
                        thread,
                        op: ThreadOp::Rename(title.get_untracked().trim().to_owned()),
                    });
                }
            },
            form_field(
                "thread.name",
                text_input("rename-title", "thread.name", "", false, title),
            ),
        ))
}

/// What a bot remembers, and a search over it.
fn memory_dialog(store: BokiStore, bot: Signal<Option<String>>) -> impl IntoElement {
    let open = computed(move || bot.with(Option::is_some));
    when(
        move || open.get(),
        move || {
            let query = signal(SharedString::default());
            let search = move || {
                if let Some(bot) = bot.get_untracked() {
                    store.read_memory(bot, query.get_untracked().trim().to_owned());
                }
            };
            let found = computed(move || {
                let bot = bot.get()?;
                store
                    .read(|s| s.memory_view.clone())
                    .filter(|v| v.bot == bot)
                    .and_then(|v| v.result)
            });
            dialog()
                .open(true)
                .dialog_test_id("bot-memory-panel")
                .panel_class("max-w-xl")
                .on_open_change(move |next: &bool| {
                    if !*next {
                        bot.set(None);
                    }
                })
                .child(
                    dialog_header().child(dialog_title().child(text(move || tr("memory.title")))),
                )
                .child(
                    dialog_body().child(
                        view()
                            .app_class("gap-4")
                            .child(
                                view()
                                    .app_class("flex-row items-center gap-2")
                                    .child(
                                        view()
                                            .app_class("min-w-0 flex-1")
                                            .on_key_down(move |e: &KeyEvent| {
                                                if e.key == "Enter" {
                                                    search();
                                                }
                                            })
                                            .child(text_input(
                                                "memory-query",
                                                "memory.search",
                                                "memory.search",
                                                false,
                                                query,
                                            )),
                                    )
                                    .child(quiet_btn(
                                        "memory-search",
                                        move || tr("nav.search"),
                                        false,
                                        search,
                                    )),
                            )
                            .child(scroll_area().app_class("max-h-80").child(dynamic(move || {
                                match found.get() {
                                    None => view()
                                        .app_class("flex-row items-center gap-2")
                                        .child(crate::corgi::Scene::Search.sticker(48.0))
                                        .child(caption(move || tr("memory.reading")))
                                        .into_element(),
                                    Some(Err(err)) => label(say(&err)).into_element(),
                                    Some(Ok(notes)) if notes.is_empty() => {
                                        caption(move || tr("memory.none")).into_element()
                                    }
                                    Some(Ok(notes)) => view()
                                        .app_class("gap-4")
                                        .children(notes.into_iter().map(|(title, note)| {
                                            view()
                                                .app_class("gap-0.5")
                                                .child(caption(title))
                                                .child(label(note))
                                        }))
                                        .into_element(),
                                }
                            }))),
                    ),
                )
                .child(dialog_footer().child(primary_btn(
                    "memory-close",
                    move || tr("action.done"),
                    false,
                    move || bot.set(None),
                )))
        },
    )
}

/// The forms that make or change a bot, a channel, a chat or a topic's limit.
pub fn editor(nav: Nav) -> impl IntoElement {
    dynamic(move || match nav.editor.get() {
        Some(editor) => untracked(move || editor_form(nav, editor).into_element()),
        None => view().into_element(),
    })
}

fn editor_form(nav: Nav, editor: Editor) -> impl IntoElement {
    let (name, words) = match &editor {
        Editor::Bot(Some(bot)) => (bot.name.clone(), bot.instructions.clone()),
        Editor::Channel(Some(channel)) => (channel.name.clone(), channel.announcement.clone()),
        Editor::Limit(topic) => (
            topic.budget.map(|n| n.to_string()).unwrap_or_default(),
            String::new(),
        ),
        _ => Default::default(),
    };
    let name = signal(SharedString::from(name));
    let words = signal(SharedString::from(words));
    let (dialog_id, title, submit) = match &editor {
        Editor::Bot(None) => ("bot-dialog", "bots.new", ("bot-save", "action.create")),
        Editor::Bot(Some(_)) => ("bot-dialog", "bots.edit", ("bot-save", "action.save")),
        Editor::Channel(None) => (
            "channel-dialog",
            "channels.new",
            ("channel-dialog-save", "action.create"),
        ),
        Editor::Channel(Some(_)) => (
            "channel-dialog",
            "channels.edit",
            ("channel-dialog-save", "action.save"),
        ),
        Editor::Thread(_) => (
            "thread-dialog",
            "thread.new",
            ("thread-save", "action.create"),
        ),
        Editor::Limit(_) => (
            "limit-dialog",
            "topics.limit",
            ("budget-save", "action.save"),
        ),
    };
    let body = match &editor {
        Editor::Bot(_) => view()
            .app_class("gap-4")
            .child(form_field(
                "bots.name",
                text_input("bot-name", "bots.name", "bots.nameExample", false, name),
            ))
            .child(form_field(
                "bots.role",
                text_area("bot-instructions", "bots.role", "bots.roleExample", words),
            )),
        Editor::Channel(_) => view()
            .app_class("gap-4")
            .child(form_field(
                "channels.name",
                text_input(
                    "channel-dialog-name",
                    "channels.name",
                    "channels.nameExample",
                    false,
                    name,
                ),
            ))
            .child(form_field(
                "channels.about",
                text_area(
                    "channel-dialog-announcement",
                    "channels.about",
                    "channels.aboutExample",
                    words,
                ),
            )),
        Editor::Thread(_) => view().child(form_field(
            "thread.name",
            text_input(
                "thread-title",
                "thread.name",
                "thread.nameExample",
                false,
                name,
            ),
        )),
        Editor::Limit(topic) => {
            let used = topic.budget_spent;
            view()
                .app_class("gap-3")
                .child(form_field(
                    "topics.tokens",
                    text_input(
                        "topic-budget",
                        "topics.tokens",
                        "topics.noLimit",
                        false,
                        name,
                    ),
                ))
                .child(caption(move || trf!("topics.used", count = used)))
        }
    };
    let blank_is_fine = matches!(editor, Editor::Limit(_));
    // One name per form, so that pressing twice makes one thing.
    let identity = new_id("id");
    held_dialog(
        dialog_id,
        move || tr(title),
        true,
        move || {
            if !nav.busy() {
                nav.editor.set(None);
            }
        },
        (submit.0, move || tr(submit.1)),
        move || nav.busy() || (!blank_is_fine && name.with(|n| n.trim().is_empty())),
        move || {
            let id = match &identity {
                Ok(id) => id.clone(),
                Err(err) => {
                    toast_error(say(err));
                    return;
                }
            };
            let name = name.get_untracked().trim().to_owned();
            let words = words.get_untracked().to_string();
            nav.act(match &editor {
                Editor::Bot(bot) => BoardAction::Bot {
                    id: bot.as_ref().map_or(id, |b| b.id.clone()),
                    name,
                    instructions: words,
                    edit: bot.is_some(),
                },
                Editor::Channel(channel) => BoardAction::Channel {
                    id: channel.as_ref().map_or(id, |g| g.id.clone()),
                    name,
                    announcement: words,
                },
                Editor::Thread(bot) => BoardAction::OpenThread {
                    bot: bot.clone(),
                    request: id,
                    title: name,
                },
                Editor::Limit(topic) => {
                    let budget = match name.replace([',', ' '], "").as_str() {
                        "" => None,
                        digits => match digits.parse() {
                            Ok(limit) => Some(limit),
                            Err(_) => {
                                toast_error(tr("topics.wholeNumber"));
                                return;
                            }
                        },
                    };
                    BoardAction::Options {
                        topic: topic.id.clone(),
                        archived: topic.archived,
                        pinned: topic.pinned,
                        budget,
                    }
                }
            });
        },
        body,
    )
}

/// Which bot a page is about: the one of the chat shown last, until another is picked.
pub fn bot_pick(
    test_id: &'static str,
    store: BokiStore,
    changed: impl Fn() + Copy + 'static,
) -> (Memo<Option<Agent>>, impl IntoElement) {
    let picked = signal(None::<String>);
    let bot = computed(move || {
        store.read(|s| {
            let mut active = super::nav::active_bots(&s.board);
            if let Some(id) = picked.get() {
                return active.find(|a| a.id == id).cloned();
            }
            super::nav::active_bots(&s.board)
                .find(|a| s.board.thread_bots.get(s.active_thread_id.as_ref()) == Some(&a.id))
                .or_else(|| active.next())
                .cloned()
        })
    });
    (
        bot,
        dynamic(move || {
            let now = bot.get();
            let picks = store.read(|s| {
                super::nav::active_bots(&s.board)
                    .map(|a| {
                        let id = a.id.clone();
                        Pick::choice(
                            a.name.clone(),
                            now.as_ref().is_some_and(|n| n.id == a.id),
                            move || {
                                picked.set(Some(id.clone()));
                                changed();
                            },
                        )
                    })
                    .collect::<Vec<_>>()
            });
            pick_btn(
                test_id,
                false,
                now.map_or_else(|| tr("bots.choose"), |b| b.name.into()),
                picks,
            )
        }),
    )
}

/// Which bot sums up a channel, or every channel, for the owner.
pub fn chief_pick(nav: Nav, channel: Option<String>) -> impl IntoElement {
    use crate::board::BoardScope;
    dynamic(move || {
        let scope = channel
            .clone()
            .map_or(BoardScope::Global, |channel_id| BoardScope::Channel {
                channel_id,
            });
        let picks_of = |now: Option<String>| {
            let set = |bot: Option<String>| {
                let channel = channel.clone();
                move || {
                    nav.act(BoardAction::Chief {
                        channel: channel.clone(),
                        bot: bot.clone(),
                    });
                }
            };
            let mut picks = vec![Pick::choice(tr("home.noChief"), now.is_none(), set(None))];
            picks.extend(nav.board.with(|b| {
                super::nav::active_bots(b)
                    .map(|a| {
                        Pick::choice(
                            a.name.clone(),
                            now.as_ref() == Some(&a.id),
                            set(Some(a.id.clone())),
                        )
                    })
                    .collect::<Vec<_>>()
            }));
            picks
        };
        let now = nav.board.with(|b| {
            b.chiefs
                .iter()
                .find(|c| c.scope == scope)
                .and_then(|c| c.bot_id.as_ref())
                .map(|id| id.to_string())
        });
        let name = now.as_ref().map_or_else(
            || tr("home.noChief"),
            |id| nav.board.with(|b| super::nav::bot_name(b, id)),
        );
        pick_btn(
            "chief-menu",
            true,
            trf!("home.chief", name = name),
            picks_of(now),
        )
    })
}

/// The chats of this bot; or, beside a topic, the chat a bot worked on it in.
pub fn chats_pane(nav: Nav, topic: bool) -> impl IntoElement {
    let store = nav.store;
    let close = icon_btn("inspector-close", "x", "action.close", false, move || {
        nav.inspect.set(false);
    });
    if topic {
        return view()
            .flex_1()
            .child(
                bar()
                    .child(bar_title(move || {
                        store.read(|s| s.speaker(&s.active_thread_id))
                    }))
                    .child(close),
            )
            .child(chat::chat_view(nav, true))
            .into_element();
    }
    let threads = computed(move || {
        let bot = nav.active().map(|b| b.id);
        store.read(|s| {
            s.threads
                .iter()
                .filter(|t| s.board.thread_bots.get(t.id.as_ref()) == bot.as_ref())
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    view()
        .flex_1()
        .child(
            bar()
                .child(bar_title(move || {
                    trf!(
                        "thread.of",
                        name = nav.active().map(|b| b.name).unwrap_or_default()
                    )
                }))
                .child(close),
        )
        .child(
            list(
                move || threads.with(Vec::len),
                move |at| {
                    let thread = computed(move || threads.with(|t| t.get(at.index()).cloned()));
                    let selected = computed(move || {
                        thread.with(|t| {
                            t.as_ref()
                                .is_some_and(|t| store.read(|s| s.active_thread_id == t.id))
                        })
                    });
                    view()
                        .app_class("px-2")
                        .child(thread_row(nav, "thread-row", thread, selected))
                },
            )
            .test_id("thread-list")
            .key_at(move |i| threads.with(|t| t[i].id.clone()))
            .estimated_item_size(px(54.0))
            .row_gap(px(2.0))
            .content_padding_y(px(8.0))
            .flex_1(),
        )
        .into_element()
}
