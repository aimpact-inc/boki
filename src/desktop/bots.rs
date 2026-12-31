//! Bots: their rows, what can be done with one, the forms that make them, what they remember, and
//! their chats beside the main pane.

use byok_bot_collaboration::rules::{Choice, Standing};
use nsh_core::prelude::*;
use nsh_design::toast_error;

use super::nav::{Editor, Nav, ProfileTab, new_id};
use super::{chat, thread_row};
use crate::board::{Agent, BoardAction, Control, Effort, LeadModel, ThreadInfo, ThreadOp};
use crate::conversation::thread_name;
use crate::store::{
    BokiState, BokiStore, DesktopTab, LocalAgent, ProviderKeyState, ThreadKind, ThreadStatus,
    ThreadSummary,
};
use crate::trf;
use crate::ui::{
    Line, MenuAction, Pick, bar_title, caption, confirm, empty_pane, form_dialog, form_field,
    held_dialog, icon_btn, inset_bar, line_row, pick_btn, pick_btn_at, row_menu, say, service_name,
    status_glyph, text_area, text_input, thread_line, thread_look, tr, waiting_count,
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
        waiting_count(computed(move || Some(waiting.get()))),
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
    enabled: bool,
    /// The models of an agent, each with what a bot calls the two together.
    kinds: Vec<(String, SharedString)>,
}

impl Model {
    /// Whether `choice` is this one, or a model of it that it may not have listed yet.
    fn holds(&self, choice: &str) -> bool {
        choice == self.id
            || LocalAgent::chosen(choice).is_some_and(|choice| {
                LocalAgent::chosen(&self.id).is_some_and(|own| own.agent == choice.agent)
            })
    }

    /// Its models, and the chosen one of `now` also while the agent does not list it. It then has only
    /// its id for a name.
    fn kinds_with(&self, now: Option<&str>) -> Vec<(String, SharedString)> {
        let mut kinds = self.kinds.clone();
        if let Some(now) = now.filter(|now| self.holds(now))
            && let Some(model) = LocalAgent::chosen(now).and_then(|choice| choice.model)
            && !kinds.iter().any(|(id, _)| id == now)
        {
            kinds.push((now.to_owned(), model.to_owned().into()));
        }
        kinds
    }

    fn name_of(&self, choice: &str) -> SharedString {
        let mut kinds = self.kinds_with(Some(choice)).into_iter();
        let kind = kinds.find(|(id, _)| id == choice);
        kind.map_or_else(|| self.name.clone(), |(_, name)| name)
    }
}

/// The lines for `models`. `lines` makes those of one choice, from its id and its name.
fn model_picks(
    models: &[Model],
    now: Option<&str>,
    lines: impl Fn(&str, &SharedString) -> Vec<Pick>,
) -> Vec<Pick> {
    let of_model = |model: &Model| {
        let own = lines(&model.id, &model.label);
        let kinds = model.kinds_with(now);
        if !model.enabled || kinds.is_empty() {
            let own = own.into_iter();
            return own.map(|pick| pick.disabled(!model.enabled)).collect();
        }
        let kinds = kinds.iter().flat_map(|(id, name)| lines(id, name));
        vec![Pick::Kinds {
            id: format!("bot-{}", model.id.replace(':', "-")).into(),
            label: model.label.clone(),
            checked: now.is_some_and(|now| model.holds(now)),
            picks: lines(&model.id, &tr("bots.defaultModel"))
                .into_iter()
                .chain(kinds)
                .collect(),
        }]
    };
    models.iter().flat_map(of_model).collect()
}

fn models_of(s: &BokiState) -> Vec<Model> {
    let keyed = s.providers.iter().map(|p| Model {
        id: p.name.to_string(),
        name: p.name.clone(),
        label: format!("{} · {}", p.name, p.model).into(),
        enabled: p.key_state != ProviderKeyState::Missing,
        kinds: Vec::new(),
    });
    let local = s
        .agents
        .iter()
        .filter(|a| a.state != crate::store::AgentState::DetectedOnly)
        .map(|a| Model {
            id: a.choice(),
            name: service_name(&a.id),
            label: service_name(&a.id),
            enabled: a.refusal().is_none(),
            kinds: a
                .models
                .iter()
                .map(|m| (a.choice_of(&m.id), m.name.clone()))
                .collect(),
        });
    keyed.chain(local).collect()
}

/// What the bot answers with, by name.
fn model_title(s: &BokiState, models: &[Model], chosen: Option<&str>) -> SharedString {
    let Some(chosen) = chosen else {
        let auto = s.agents.iter().find(|a| a.works_unchosen());
        return auto.filter(|_| s.providers.is_empty()).map_or_else(
            || tr("bots.defaultModel"),
            |a| crate::trf!("agents.auto", name = service_name(&a.id)),
        );
    };
    models.iter().find(|p| p.holds(chosen)).map_or_else(
        || service_name(LocalAgent::chosen(chosen).map_or(chosen, |choice| choice.agent)),
        |p| p.name_of(chosen),
    )
}

/// What answers for a bot, as the Host settles it when the owner has chosen nothing.
fn seat_of(s: &BokiState, chosen: Option<String>) -> Option<String> {
    chosen.or_else(|| {
        if s.providers.is_empty() {
            let mut agents = s.agents.iter();
            return agents.find(|a| a.works_unchosen()).map(LocalAgent::choice);
        }
        let mut keyed = s.providers.iter();
        let ready = keyed.find(|p| p.key_state != ProviderKeyState::Missing);
        ready.map(|p| p.name.to_string())
    })
}

/// How long a model thinks. The levels are the agent's own, so one without a name here keeps its word.
fn effort_name(level: &str) -> SharedString {
    match level {
        "low" => tr("effort.low"),
        "medium" => tr("effort.medium"),
        "high" => tr("effort.high"),
        "xhigh" => tr("effort.xhigh"),
        "max" => tr("effort.max"),
        other => other.to_owned().into(),
    }
}

/// The model of this chat and how long it thinks. Another agent is chosen in the profile of the bot,
/// so only the models of the one that answers are here.
pub fn chat_model_pick(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    dynamic(move || {
        let Some(bot) = nav.active() else {
            return view().into_element();
        };
        let (chosen, effort) = nav.board.with(|b| {
            (
                b.automation.models.get(&bot.id).cloned(),
                b.automation.efforts.get(&bot.id).cloned(),
            )
        });
        let (models, title, seat) = store.read(|s| {
            let models = models_of(s);
            let title = model_title(s, &models, chosen.as_deref());
            (models, title, seat_of(s, chosen.clone()))
        });
        let agent = seat.as_deref().and_then(LocalAgent::chosen);
        let effort = effort.filter(|it| Some(&it.provider) == seat.as_ref());

        let pick = |choice: &str, name: SharedString, enabled: bool| {
            let (id, provider) = (bot.id.clone(), choice.to_owned());
            Pick::choice(name, seat.as_deref() == Some(choice), move || {
                nav.manage(Control::Model {
                    bot: id.clone(),
                    provider: Some(provider.clone()),
                });
            })
            .disabled(!enabled)
        };
        let mut picks = Vec::new();
        if agent.is_some() {
            let own = models
                .iter()
                .find(|m| seat.as_deref().is_some_and(|seat| m.holds(seat)));
            if let Some(own) = own {
                picks.push(Pick::Title(own.label.clone()));
                picks.push(pick(&own.id, tr("bots.defaultModel"), own.enabled));
                let kinds = own.kinds_with(seat.as_deref()).into_iter();
                picks.extend(kinds.map(|(id, name)| pick(&id, name, own.enabled)));
            }
        } else {
            let keyed = models
                .iter()
                .filter(|m| LocalAgent::chosen(&m.id).is_none());
            picks.extend(keyed.map(|m| pick(&m.id, m.label.clone(), m.enabled)));
        }

        let offered = agent.and_then(|agent| {
            store.read(|s| {
                let local = s.agents.iter().find(|a| a.id == agent.agent && a.effort)?;
                let model = local.model(agent.model)?;
                Some((model.efforts.clone(), model.default_effort.clone()))
            })
        });
        let (levels, usual) = offered.unwrap_or_default();
        // One that the model has stopped offering stays here, so that the owner can take it back.
        if let Some(provider) = seat
            .clone()
            .filter(|_| !levels.is_empty() || effort.is_some())
        {
            let now = effort.as_ref().map(|it| it.level.clone());
            let line = |name: SharedString, level: Option<String>| {
                let (id, provider) = (bot.id.clone(), provider.clone());
                Pick::choice(name, now == level, move || {
                    let choice = level.clone().map(|level| Effort {
                        provider: provider.clone(),
                        level,
                    });
                    nav.manage(Control::Effort {
                        bot: id.clone(),
                        choice,
                    });
                })
            };
            let usual = usual.map_or_else(
                || tr("effort.default"),
                |level| trf!("effort.defaultOf", level = effort_name(&level)),
            );
            let mut lines = vec![line(usual.clone(), None)];
            lines.extend(
                levels
                    .iter()
                    .map(|level| line(effort_name(level), Some(level.clone()))),
            );
            let current = now.as_deref().map_or(usual, effort_name);
            picks.push(Pick::More {
                id: "bot-effort",
                label: trf!("effort.now", level = current),
                picks: lines,
            });
        }
        picks.push(Pick::link("bots.changeAgent", move || {
            nav.open_profile(ProfileTab::Persona);
        }));
        let title = match &effort {
            Some(it) => format!("{title} · {}", effort_name(&it.level)).into(),
            None => title,
        };
        pick_btn_at(Align::End, "bot-model", true, title, picks).into_element()
    })
}

/// Which model or agent answers for the bot, and which ones do its other work.
pub fn model_pick(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    dynamic(move || {
        let Some(bot) = nav.active() else {
            return view().into_element();
        };
        let models = store.read(models_of);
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
        let title = store.read(|s| model_title(s, &models, model.as_deref()));
        let choices = |now: Option<String>,
                       first: SharedString,
                       set: fn(String, Option<String>) -> Control| {
            let id = bot.id.clone();
            let mut picks = Vec::new();
            let chosen = now.as_deref().and_then(LocalAgent::chosen);
            if chosen.is_some_and(|choice| choice.agent == LocalAgent::RETIRED_CURSOR) {
                picks.push(Pick::Title(tr("agents.selectAgain")));
            }
            picks.push(Pick::choice(first, now.is_none(), move || {
                nav.manage(set(id.clone(), None));
            }));
            picks.extend(model_picks(&models, now.as_deref(), |choice, name| {
                let (id, choice) = (bot.id.clone(), choice.to_owned());
                let is_now = now.as_deref() == Some(&*choice);
                vec![Pick::choice(name.clone(), is_now, move || {
                    nav.manage(set(id.clone(), Some(choice.clone())));
                })]
            }));
            picks
        };
        let mut picks = choices(model, tr("bots.defaultModel"), |bot, provider| {
            Control::Model { bot, provider }
        });
        picks.push(Pick::More {
            id: "bot-task-executor",
            label: tr("bots.taskExecutor"),
            picks: choices(worker, tr("bots.autoDelegate"), |bot, provider| {
                Control::TaskModel { bot, provider }
            }),
        });
        picks.push(Pick::More {
            id: "bot-model-tasks",
            label: tr("bots.modelTasks"),
            picks: choices(tasks, tr("bots.sameModel"), |bot, provider| {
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
        let now = summaries.as_ref().map(|now| now.provider.as_str());
        leads.extend(model_picks(&models, now, |provider, name| {
            let line = |low_effort| {
                let choice = LeadModel {
                    provider: provider.to_owned(),
                    low_effort,
                };
                let label = if low_effort {
                    trf!("bots.modelBrief", model = name.clone())
                } else {
                    name.clone()
                };
                let id = bot.id.clone();
                Pick::choice(label, summaries.as_ref() == Some(&choice), move || {
                    nav.manage(Control::LeadModel {
                        bot: id.clone(),
                        choice: Some(choice.clone()),
                    });
                })
            };
            [false, true].map(line).into()
        }));
        picks.push(Pick::More {
            id: "bot-model-summaries",
            label: tr("bots.modelSummaries"),
            picks: leads,
        });
        if let Some(now) = chief {
            picks.push(Pick::More {
                id: "bot-model-updates",
                label: tr("bots.modelUpdates"),
                picks: choices(now, tr("bots.sameModel"), |bot, provider| {
                    Control::ChiefModel { bot, provider }
                }),
            });
        }
        picks.push(Pick::link("bots.models", move || {
            store.set_desktop_tab(DesktopTab::Providers);
        }));
        pick_btn_at(Align::End, "profile-model", false, title, picks).into_element()
    })
}

/// What can be done with the thread `id`: its last answer read, its result put where it belongs.
fn thread_actions(nav: Nav, id: &str, info: &ThreadInfo) -> Vec<MenuAction> {
    let mut actions = Vec::new();
    if let Some(turn) = info.last.clone() {
        actions.push(MenuAction::new(
            "thread-read",
            "thread.read",
            "check",
            on_thread(nav, id, ThreadOp::Read(turn)),
        ));
    }
    if let Some(turn) = &info.review {
        for (name, key, icon, choice) in [
            ("review-later", "thread.later", "clock", Choice::Later),
            ("review-park", "thread.park", "inbox", Choice::Park),
            ("review-resume", "thread.resume", "play", Choice::Resume),
            ("review-close", "thread.done", "check-check", Choice::Close),
        ] {
            actions.push(MenuAction::new(
                name,
                key,
                icon,
                on_thread(nav, id, ThreadOp::Review(turn.clone(), choice)),
            ));
        }
    }
    actions
}

fn on_thread(nav: Nav, id: &str, op: ThreadOp) -> impl Fn() + 'static {
    let thread = id.to_owned();
    move || {
        nav.manage(Control::Thread {
            thread: thread.clone(),
            op: op.clone(),
        });
    }
}

/// Everything else about a bot and its main chat.
pub fn chat_menu(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    dynamic(move || {
        let Some(bot) = nav.active() else {
            return view().into_element();
        };
        let info = nav.board.with(|b| b.thread_info.get(&bot.main).cloned());
        let held = move || nav.busy();
        let mut actions = Vec::new();
        if let Some(info) = info {
            actions.extend(thread_actions(nav, &bot.main, &info));
            let clear = std::rc::Rc::new(on_thread(nav, &bot.main, ThreadOp::Clear));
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
        }
        let (rests, leaves) = (bot.id.clone(), bot.clone());
        let paused = bot.standing == Standing::Suspended;
        actions.push(MenuAction::new(
            "bot-memory",
            "bots.memory",
            "book-open",
            move || nav.open_profile(ProfileTab::Memory),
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
            move || nav.open_profile(ProfileTab::Persona),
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
                "bot-edit" | "bot-memory" | "bot-schedule" => action,
                _ => action.disabled(held),
            })
            .collect();
        row_menu("thread-menu", move || tr("action.more"), actions).into_element()
    })
}

/// What can be done with the chat on the right.
fn side_menu(nav: Nav, at: Memo<SharedString>) -> impl IntoElement {
    let renaming = signal(None::<String>);
    let title = signal(SharedString::default());
    let rename_open = signal(false);
    view()
        .child(dynamic(move || {
            let id = at.get();
            let Some(info) = nav.board.with(|b| b.thread_info.get(id.as_ref()).cloned()) else {
                return view().into_element();
            };
            let mut actions = thread_actions(nav, &id, &info);
            let (named, now) = (id.to_string(), info.title.clone());
            actions.push(MenuAction::new(
                "thread-rename",
                "thread.rename",
                "pencil",
                move || {
                    title.set(now.clone().into());
                    renaming.set(Some(named.clone()));
                    rename_open.set(true);
                },
            ));
            actions.push(if info.open {
                MenuAction::new(
                    "thread-close",
                    "thread.close",
                    "archive",
                    on_thread(nav, &id, ThreadOp::Close),
                )
            } else {
                MenuAction::new(
                    "thread-reopen",
                    "thread.reopen",
                    "rotate-ccw",
                    on_thread(nav, &id, ThreadOp::Reopen),
                )
            });
            let actions = actions
                .into_iter()
                .map(|action| action.disabled(move || nav.busy()))
                .collect();
            row_menu("side-menu", move || tr("action.more"), actions).into_element()
        }))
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

/// The forms that make a bot, and make or change a channel, a chat or a topic's limit.
pub fn editor(nav: Nav) -> impl IntoElement {
    dynamic(move || match nav.editor.get() {
        Some(editor) => untracked(move || editor_form(nav, editor).into_element()),
        None => view().into_element(),
    })
}

fn editor_form(nav: Nav, editor: Editor) -> impl IntoElement {
    let (name, words) = match &editor {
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
        Editor::Bot => ("bot-dialog", "bots.new", ("bot-save", "action.create")),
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
        Editor::Bot => view()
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
                Editor::Bot => BoardAction::Bot {
                    id,
                    name,
                    instructions: words,
                    edit: false,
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

/// Which bot a page is about: the one of the chat shown last, until another is `picked`.
pub fn bot_at_hand(store: BokiStore, picked: Signal<Option<String>>) -> Memo<Option<Agent>> {
    computed(move || {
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
    })
}

/// Picks another bot for [`bot_at_hand`].
pub fn bot_pick(
    test_id: &'static str,
    store: BokiStore,
    bot: Memo<Option<Agent>>,
    picked: Signal<Option<String>>,
) -> impl IntoElement {
    dynamic(move || {
        let now = bot.get();
        let picks = store.read(|s| {
            super::nav::active_bots(&s.board)
                .map(|a| {
                    let id = a.id.clone();
                    Pick::choice(
                        a.name.clone(),
                        now.as_ref().is_some_and(|n| n.id == a.id),
                        move || picked.set(Some(id.clone())),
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
    })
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

/// The name of a chat where its bot is known: without the bot's own in front.
fn own_name(state: &BokiState, thread: &ThreadSummary) -> SharedString {
    if thread.kind == ThreadKind::Main {
        return thread_name(state, thread);
    }
    let info = state.board.thread_info.get(thread.id.as_ref());
    info.map(|i| say(&i.title)).unwrap_or_default()
}

fn close_btn(nav: Nav) -> impl IntoElement {
    icon_btn("inspector-close", "x", "action.close", false, move || {
        nav.inspect.set(false);
    })
}

/// One chat beside the main pane, with its own message box: another chat of the bot at hand, or
/// beside a topic the bot's main one.
pub fn side_chat(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    let at = computed(move || nav.side_chat().unwrap_or_default());
    let thread = computed(move || {
        let at = at.get();
        store.read(|s| s.threads.iter().find(|t| t.id == at).cloned())
    });
    let of_bot =
        computed(move || thread.with(|t| t.as_ref().is_some_and(|t| t.kind != ThreadKind::Main)));
    let look = computed(move || {
        thread_look(thread.with(|t| t.as_ref().map_or(ThreadStatus::Idle, |t| t.status)))
    });
    view()
        .test_id("side-chat")
        .flex_1()
        .child(
            inset_bar()
                .child(when(
                    move || of_bot.get(),
                    move || {
                        icon_btn(
                            "side-back",
                            "chevron-left",
                            "action.back",
                            false,
                            move || {
                                store.update(|s| s.side_thread_id = None);
                            },
                        )
                    },
                ))
                .child(bar_title(move || {
                    thread.with(|t| {
                        t.as_ref()
                            .map(|t| store.read(|s| own_name(s, t)))
                            .unwrap_or_default()
                    })
                }))
                .child(when(
                    move || !look.get().icon.is_empty(),
                    move || {
                        view()
                            .test_id("side-status")
                            .app_class("shrink-0 flex-row items-center gap-1.5 px-1")
                            .child(status_glyph(move || look.get()))
                            .child(caption(move || look.get().word()))
                    },
                ))
                .child(when(
                    move || of_bot.get() && !at.with(|id| crate::managed::owns(id)),
                    move || side_menu(nav, at),
                ))
                .child(close_btn(nav)),
        )
        .child(chat::side_chat(nav, at))
}

/// The other chats of the bot at hand; its main one stands in the main pane.
pub fn chats_pane(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    let threads = computed(move || {
        let bot = nav.active().map(|b| b.id);
        store.read(|s| {
            s.threads
                .iter()
                .filter(|t| t.kind != ThreadKind::Main && !crate::managed::owns(t.id.as_ref()))
                .filter(|t| s.board.thread_bots.get(t.id.as_ref()) == bot.as_ref())
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let none = computed(move || threads.with(Vec::is_empty));
    view()
        .flex_1()
        .child(
            inset_bar()
                .child(bar_title(move || {
                    trf!(
                        "thread.of",
                        name = nav.active().map(|b| b.name).unwrap_or_default()
                    )
                }))
                .child(close_btn(nav)),
        )
        .child(dynamic(move || {
            if none.get() {
                return untracked(|| empty_pane("messages-square", "thread.none").into_element());
            }
            untracked(|| {
                list(
                    move || threads.with(Vec::len),
                    move |at| {
                        let thread = computed(move || threads.with(|t| t.get(at.index()).cloned()));
                        view().app_class("px-2").child(thread_row(
                            nav,
                            "thread-row",
                            thread,
                            own_name,
                        ))
                    },
                )
                .test_id("thread-list")
                .key_at(move |i| threads.with(|t| t[i].id.clone()))
                .estimated_item_size(px(54.0))
                .row_gap(px(2.0))
                .content_padding_y(px(8.0))
                .flex_1()
                .into_element()
            })
        }))
}
