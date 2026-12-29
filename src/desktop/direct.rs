//! A local, explicitly chosen OAR conversation. Its draft and turns belong to one
//! CLI and one desktop window. No data from a Bot, a phone or another CLI enters it.
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use nsh_core::prelude::*;
use oar::local::Agent;
use tokio::sync::watch;

use super::nav::{Nav, sidebar_btn};
use crate::agents::text::{self as agent_text, Problem};
use crate::store::{AgentState, DesktopTab};
use crate::trf;
use crate::ui::{
    Composer, ComposerIds, Pick, bar, bar_title, caption, confirm, copy_icon, heading, icon_btn,
    owner_bubble, pick_btn, prose, quiet_btn, tr,
};

#[derive(Clone, Copy)]
pub struct Chats {
    owner: Owner,
    current: Signal<Option<Agent>>,
    back: Stored<DesktopTab>,
    sessions: Stored<HashMap<Agent, Chat>>,
}

#[derive(Clone, Copy)]
struct Chat {
    profile: Agent,
    draft: Signal<SharedString>,
    turns: Signal<Vec<Turn>>,
    status: Signal<Status>,
    stop: Stored<Option<Arc<AtomicBool>>>,
}

#[derive(Clone, PartialEq)]
struct Turn {
    question: SharedString,
    answer: SharedString,
    completed: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Idle,
    Checking,
    Available,
    Responding,
    Problem(Problem),
}

impl Chats {
    pub fn new() -> Self {
        Self {
            owner: Owner::current(),
            current: signal(None),
            back: stored(DesktopTab::Chat),
            sessions: stored(HashMap::new()),
        }
    }

    pub fn open(self, nav: Nav, profile: Agent) {
        let tab = nav.store.read_untracked(|s| s.desktop_tab);
        if tab != DesktopTab::TextChat {
            self.back.replace(tab);
        }
        self.sessions.with(|sessions| {
            sessions.entry(profile).or_insert_with(|| {
                self.owner.run(|| {
                    let chat = Chat {
                        profile,
                        draft: signal(SharedString::default()),
                        turns: signal(Vec::new()),
                        status: signal(Status::Idle),
                        stop: stored(None),
                    };
                    cleanup(move || chat.cancel());
                    chat
                })
            });
        });
        self.current.set(Some(profile));
        nav.store.set_desktop_tab(DesktopTab::TextChat);
    }
}

pub fn profiles(agents: &[crate::store::LocalAgent]) -> impl Iterator<Item = Agent> + '_ {
    agents.iter().filter_map(|a| match a.state {
        AgentState::TextOnly(profile) => Some(profile),
        _ => None,
    })
}

pub fn choices(nav: Nav, current: Option<Agent>) -> Vec<Pick> {
    nav.store.read(|s| {
        profiles(&s.agents)
            .map(|profile| {
                Pick::choice(profile.name(), Some(profile) == current, move || {
                    nav.direct.open(nav, profile)
                })
            })
            .collect()
    })
}

impl Chat {
    fn busy(self) -> bool {
        matches!(self.status.get(), Status::Checking | Status::Responding)
    }

    fn cancel(self) {
        self.stop.try_with(|stop| {
            if let Some(flag) = stop {
                flag.store(true, Ordering::Release);
            }
        });
    }

    fn check(self, owner: Owner) {
        if self.busy() {
            return;
        }
        self.status.set(Status::Checking);
        owner.run(|| {
            spawn(async move {
                let result = background(agent_text::check(self.profile))
                    .await
                    .unwrap_or(Err(Problem::Unavailable));
                self.status.set(match result {
                    Ok(()) => Status::Available,
                    Err(e) => Status::Problem(e),
                });
            })
        });
    }

    fn submit(self, owner: Owner) {
        let question = self.draft.get_untracked();
        if self.busy() || question.trim().is_empty() {
            return;
        }
        // OAR opens a fresh ACP session for each prompt. Only completed exchanges
        // from this same conversation are included in the next request.
        let input = self.turns.with_untracked(|turns| {
            let history = turns.iter().filter(|turn| turn.completed)
                .map(|turn| serde_json::json!({
                    "user": turn.question.as_ref(),
                    "assistant": turn.answer.as_ref()
                })).collect::<Vec<_>>();
            if history.is_empty() {
                return question.to_string();
            }
            let previous = serde_json::Value::Array(history);
            format!("Previous exchanges in this chat (JSON):\n{previous}\n\nCurrent message:\n{question}")
        });
        let cancel = Arc::new(AtomicBool::new(false));
        self.stop.replace(Some(cancel.clone()));
        self.draft.set(SharedString::default());
        self.turns.update(|turns| {
            turns.push(Turn {
                question,
                answer: SharedString::default(),
                completed: false,
            })
        });
        self.status.set(Status::Responding);
        owner.run(|| {
            spawn(async move {
                let (tx, mut rx) = watch::channel(String::new());
                let pending = background(agent_text::ask(self.profile, input, cancel.clone(), tx));
                while rx.changed().await.is_ok() {
                    if !cancel.load(Ordering::Acquire) {
                        let answer = SharedString::from(rx.borrow_and_update().clone());
                        self.turns.update(|rows| {
                            if let Some(last) = rows.last_mut() {
                                last.answer = answer
                            }
                        });
                    }
                }
                let result = pending.await.unwrap_or(Err(Problem::Unavailable));
                self.stop.replace(None);
                match result {
                    Ok(answer) if !cancel.load(Ordering::Acquire) => {
                        self.turns.update(|rows| {
                            if let Some(last) = rows.last_mut() {
                                last.answer = answer.into();
                                last.completed = true;
                            }
                        });
                        self.status.set(Status::Idle);
                    }
                    other => {
                        if self.draft.with_untracked(|s| s.is_empty())
                            && let Some(q) = self
                                .turns
                                .with_untracked(|rows| rows.last().map(|t| t.question.clone()))
                        {
                            self.draft.set(q);
                        }
                        self.status
                            .set(Status::Problem(other.err().unwrap_or(Problem::Stopped)));
                    }
                }
            })
        });
    }

    fn status_text(self) -> SharedString {
        let login = self.profile.setup().login;
        match self.status.get() {
            Status::Idle => SharedString::default(),
            Status::Checking => tr("direct.checking"),
            Status::Available => tr("direct.available"),
            Status::Responding => tr("status.working"),
            Status::Problem(Problem::Login) => trf!("direct.login", command = login),
            Status::Problem(Problem::Missing) => tr("direct.missing"),
            Status::Problem(Problem::Unknown) => tr("direct.unknown"),
            Status::Problem(Problem::Stopped) => tr("direct.stopped"),
            Status::Problem(Problem::NoAnswer) => tr("direct.noAnswer"),
            Status::Problem(Problem::Timeout) => tr("direct.timeout"),
            Status::Problem(Problem::Unavailable) => trf!("direct.error", command = login),
        }
    }

    fn messages(self) -> impl IntoElement {
        list(
            move || self.turns.with(Vec::len),
            move |at| {
                let value = computed(move || self.turns.with(|rows| rows.get(at.index()).cloned()));
                let body = computed(move || {
                    value.with(|row| row.as_ref().map(|r| r.answer.clone()).unwrap_or_default())
                });
                view()
                    .app_class("w-full max-w-3xl self-center gap-3 px-6")
                    .child(owner_bubble(
                        move || {
                            value.with(|row| {
                                row.as_ref().map(|r| r.question.clone()).unwrap_or_default()
                            })
                        },
                        computed(|| None),
                    ))
                    .child(prose(body, None))
                    .child(when(
                        move || value.with(|r| r.as_ref().is_some_and(|t| t.completed)),
                        move || dynamic(move || copy_icon("direct-copy", body.get())),
                    ))
            },
        )
        .test_id("direct-messages")
        .empty(
            view()
                .app_class("items-center gap-3 py-8 px-6")
                .child(crate::corgi::Scene::Welcome.sticker(84.0))
                .child(heading(self.profile.name())),
        )
        .estimated_item_size(px(100.0))
        .row_gap(px(16.0))
        .content_padding_y(px(16.0))
        .follow_end(Some(px(120.0)))
        .flex_1()
    }

    fn surface(self, nav: Nav) -> impl IntoElement {
        let owner = nav.direct.owner;
        let held = computed(move || {
            nav.store.read(|s| {
                s.maintenance_lock.blocks_mutations()
                    || s.looking_for_agents
                    || !s
                        .agents
                        .iter()
                        .any(|a| a.state == AgentState::TextOnly(self.profile))
            })
        });
        let busy = computed(move || self.busy());
        let lead = dynamic(move || {
            pick_btn(
                "direct-agent",
                true,
                self.profile.name().into(),
                choices(nav, Some(self.profile)),
            )
        });
        view()
            .test_id("direct-chat")
            .flex_1()
            .child(
                bar()
                    .child(sidebar_btn(nav))
                    .child(icon_btn(
                        "direct-back",
                        "arrow-left",
                        "action.back",
                        false,
                        move || nav.store.set_desktop_tab(nav.direct.back.with(|v| *v)),
                    ))
                    .child(bar_title(self.profile.name()))
                    .child(quiet_btn(
                        "direct-check",
                        || tr("direct.check"),
                        move || held.get() || busy.get(),
                        move || self.check(owner),
                    ))
                    .child(icon_btn(
                        "direct-clear",
                        "square-pen",
                        "thread.clear",
                        move || busy.get() || self.turns.with(Vec::is_empty),
                        move || {
                            confirm(
                                tr("thread.clearAsk"),
                                Some(tr("direct.clearNote")),
                                tr("thread.clearDo"),
                                move || {
                                    if !self.busy() {
                                        self.turns.set(Vec::new());
                                        self.status.set(Status::Idle);
                                    }
                                },
                            );
                        },
                    )),
            )
            .child(self.messages())
            .child(
                view()
                    .app_class("w-full max-w-3xl self-center gap-2 px-6 pb-5")
                    .child(caption(move || {
                        if held.get() {
                            tr("direct.missing")
                        } else {
                            tr("direct.note")
                        }
                    }))
                    .child(when(
                        move || self.status.get() != Status::Idle,
                        move || caption(move || self.status_text()),
                    ))
                    .child(crate::ui::chat::composer_when(
                        Composer {
                            ids: ComposerIds {
                                input: "direct-input",
                                send: "direct-send",
                                stop: "direct-stop",
                            },
                            placeholder: computed(move || {
                                trf!("chat.placeholder", name = self.profile.name())
                            }),
                            draft: computed(move || self.draft.get()),
                            disabled: held,
                            running: computed(move || self.status.get() == Status::Responding),
                            on_change: move |s| self.draft.set(s),
                            on_send: move || self.submit(owner),
                            on_stop: Box::new(move || self.cancel()),
                            on_key: Box::new(|_| {}),
                        },
                        lead,
                        view(),
                        move || !busy.get(),
                    )),
            )
    }
}

pub fn page(nav: Nav) -> impl IntoElement {
    dynamic(move || {
        let selected = nav.direct.current.get()?;
        let chat = nav
            .direct
            .sessions
            .with(|sessions| sessions.get(&selected).copied())?;
        Some(untracked(move || chat.surface(nav)))
    })
}
