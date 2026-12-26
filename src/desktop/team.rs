//! Desktop-only owner controls. The paired phone keeps its existing RPC surface.
use crate::{
    board::{BoardAction as Act, BoardScope, TopicPostKind, topic_effective_status},
    store::{BokiState, BokiStore, DesktopTab},
    ui::*,
};
use byok_bot_collaboration::rules::{Answers, Proposal, Standing, Subject};
use nsh_core::prelude::*;
use nsh_design::{ButtonSize, ButtonVariant, CardSize, CardVariant};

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
fn ids(v: Field) -> Vec<String> {
    v.get_untracked()
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_start_matches('@').to_owned())
        .collect()
}
fn limit(store: BokiStore, v: Field) -> Result<Option<u64>, ()> {
    let v = v.get_untracked();
    if v.trim().is_empty() {
        return Ok(None);
    }
    v.trim()
        .parse()
        .map(Some)
        .map_err(|_| store.set_notice(Some("Enter a whole number of tokens.".into())))
}
pub fn panel(store: BokiStore) -> impl IntoElement {
    let handle = signal(SharedString::default());
    let name = signal(SharedString::default());
    let instructions = signal(SharedString::default());
    let editing = signal(None::<String>);
    let group = signal(SharedString::default());
    let group_name = signal(SharedString::default());
    let members = signal(SharedString::default());
    let announcement = signal(SharedString::default());
    let selected = signal(None::<String>);
    let topic = signal(None::<String>);
    let targets = signal(SharedString::default());
    let message = signal(SharedString::default());
    let budget = signal(SharedString::default());
    let pinned = signal(false);
    let query = signal(SharedString::default());
    let thread_title = signal(SharedString::default());
    let board = computed(move || store.read(|s| s.board.clone()));
    let edit_team = signal(false);
    let archive = signal(None::<String>);
    let panel = view().gap_4().test_id("team-panel");
    let agents = dynamic(move || {
        let b = board.get();
        let mut panel = view().gap_2();
        if !b.inbox.is_empty() {
            panel = panel.child(section_heading("Needs attention", 2));
        }
        for entry in b.inbox {
            let kind = match entry.subject {
                Subject::Answer { .. } => "Answer",
                Subject::ToolApproval { .. } => "Tool approval",
                Subject::Failed { .. } => "Failed",
                Subject::Question { .. } => "Question",
                Subject::Card { .. } => "Decision",
                Subject::Blocked { .. } => "Blocked",
                _ => "Review",
            };
            let mut actions = view()
                .flex_row()
                .gap_2()
                .items_center()
                .child(body_text(format!("@{} · {kind}", entry.bot)))
                .child(chat(store, entry.thread.to_string(), "Open"));
            if matches!(
                entry.subject,
                Subject::Answer { .. } | Subject::Failed { .. }
            ) {
                actions = actions
                    .child(item(
                        store,
                        "Mark seen",
                        Act::Acknowledge {
                            subject: entry.subject.clone(),
                            resolve: false,
                        },
                    ))
                    .child(item(
                        store,
                        "Resolve",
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
                        .child(field("team-answer", "Answer", "Your reply", input))
                        .child(btn("team-reply", "Reply", true, move || {
                            store.board_action(Act::Answer {
                                question: id.clone(),
                                answer: input.get_untracked().to_string(),
                            })
                        }));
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
                    .child(item(store, "Approve once", decide(true)));
            } else {
                panel = panel.child(body_text(format!("{:?}", card.proposal)));
            }
            panel = panel.child(item(store, "Reject", decide(false)));
        }
        let scope = selected.get();
        let chief = b
            .chiefs
            .iter()
            .find(|a| match &a.scope {
                BoardScope::Global => scope.is_none(),
                BoardScope::Group { group_id } => Some(group_id) == scope.as_ref(),
            })
            .and_then(|a| a.bot_id.as_ref());
        let mut scopes = view().flex_row().flex_wrap().gap_2().child(btn(
            "team-global",
            "All groups",
            scope.is_none(),
            move || {
                selected.set(None);
                topic.set(None)
            },
        ));
        for g in &b.groups {
            let id = g.id.clone();
            scopes = scopes.child(btn(
                "team-group",
                g.name.clone(),
                scope.as_ref() == Some(&id),
                move || {
                    selected.set(Some(id.clone()));
                    topic.set(None);
                    targets.set(SharedString::default());
                    budget.set(SharedString::default());
                    pinned.set(false)
                },
            ));
        }
        let mut bots = view().gap_2();
        for agent in &b.agents {
            let a = agent.clone();
            let id = a.id.clone();
            let mut line = view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(body_text(format!("{} · @{id}", a.name)));
            if a.standing == Standing::Archived {
                line = line.child(caption_text("Archived"))
            } else {
                let thread_bot = id.clone();
                let paused = a.standing == Standing::Suspended;
                let chief_here = chief.is_some_and(|c| c.as_str() == id);
                line = line
                    .child(chat(store, a.main.clone(), "Chat"))
                    .child(btn("team-thread", "New thread", false, move || {
                        let title = thread_title.get_untracked();
                        if title.trim().is_empty() {
                            store.set_notice(Some("Enter a work thread title first.".into()));
                            return;
                        }
                        if let Ok(request) = BokiState::alloc_id("open") {
                            store.board_action(Act::OpenThread {
                                bot: thread_bot.clone(),
                                title: title.to_string(),
                                request: request.to_string(),
                            })
                        }
                    }))
                    .child(btn("team-edit-bot", "Edit", false, move || {
                        editing.set(Some(a.id.clone()));
                        handle.set(a.id.clone().into());
                        name.set(a.name.clone().into());
                        instructions.set(a.instructions.clone().into());
                        edit_team.set(true);
                    }))
                    .child(item(
                        store,
                        if paused { "Resume" } else { "Pause" },
                        Act::Standing {
                            id: id.clone(),
                            standing: if paused {
                                Standing::Active
                            } else {
                                Standing::Suspended
                            },
                        },
                    ));
                if !paused || chief_here {
                    line = line.child(item(
                        store,
                        if chief_here {
                            "Disable Chief"
                        } else {
                            "Make Chief"
                        },
                        Act::Chief {
                            group: scope.clone(),
                            bot: (!chief_here).then_some(id.clone()),
                        },
                    ));
                }
                if archive.get().as_ref() == Some(&id) {
                    line = line
                        .child(item(
                            store,
                            "Archive permanently",
                            Act::Standing {
                                id,
                                standing: Standing::Archived,
                            },
                        ))
                        .child(btn("team-keep", "Keep", false, move || archive.set(None)));
                } else {
                    line = line.child(btn("team-archive", "Archive", false, move || {
                        archive.set(Some(id.clone()))
                    }));
                }
            }
            bots = bots.child(line);
        }
        panel
            .child(scopes)
            .child(caption_text(format!(
                "{} Chief · {}",
                scope.as_deref().unwrap_or("Global"),
                chief.map_or("Off", |c| c.as_str())
            )))
            .child(bots)
    });
    let manage = btn("team-manage", "Manage bots & groups", false, move || {
        edit_team.set(!edit_team.get_untracked())
    });
    let editor = when(
        move || edit_team.get(),
        move || {
            view().gap_3()
        .child(card_section("team-bot-editor","Bot profile",Some("Use a unique handle for each independent agent.".into()),CardVariant::Default,CardSize::Sm,
            view().gap_2().child(field("team-handle","Handle","research",handle)).child(field("team-name","Display name","Research",name))
            .child(field("team-instructions","Standing instructions","Role, constraints and expected results",instructions))
            .child(view().flex_row().gap_2().child(btn("team-save-bot","Save bot",true,move||{
                let id=handle.get_untracked().to_string();
                let old=editing.get_untracked();
                if old.as_ref().is_some_and(|v|v!=&id){store.set_notice(Some("Bot handles are permanent. Use New bot for another identity.".into()));return}
                store.board_action(Act::Bot{id,name:name.get_untracked().to_string(),instructions:instructions.get_untracked().to_string(),edit:old.is_some()});
            })).child(btn("team-clear","New bot",false,move||{editing.set(None);for v in [handle,name,instructions]{v.set(SharedString::default())}})))))
        .child(card_section("team-group-editor","New group",None,CardVariant::Default,CardSize::Sm,
            view().gap_2().child(field("team-group-id","Group ID","research",group)).child(field("team-group-name","Name","Research team",group_name))
            .child(field("team-members","Member handles","@analyst @editor",members)).child(field("team-announcement","Announcement","Shared brief",announcement))
            .child(btn("team-create-group","Create group",true,move||store.board_action(Act::Group{id:group.get_untracked().to_string(),name:group_name.get_untracked().to_string(),announcement:announcement.get_untracked().to_string(),members:ids(members)})))))
        },
    );
    let panel = panel.child(field(
        "team-thread-title",
        "Work thread title",
        "Enter a title, then choose New thread beside a bot",
        thread_title,
    ));
    let panel = panel
        .child(section_heading("Bots & BBS", 1))
        .child(agents)
        .child(manage)
        .child(editor)
        .child(section_heading("Blackboard", 2))
        .child(field(
            "team-search",
            "Search topics",
            "Title, tags or post text",
            query,
        ));
    let topics = dynamic(move || {
        let b = board.get();
        let q = query.get().to_lowercase();
        let mut list = view().gap_3();
        if b.groups.is_empty() {
            list = list.child(body_text("Create bots and a group to start a topic."))
        }
        let mut topics = b
            .topics
            .iter()
            .filter(|t| selected.get().as_ref().is_none_or(|g| g == &t.group_id))
            .collect::<Vec<_>>();
        topics.sort_by_key(|t| (!t.pinned, std::cmp::Reverse(t.changed_seq)));
        for t in topics {
            let posts = b
                .posts
                .iter()
                .filter(|p| p.topic_id == t.id)
                .collect::<Vec<_>>();
            if !q.is_empty()
                && !t.title.to_lowercase().contains(&q)
                && !posts.iter().any(|p| p.text.to_lowercase().contains(&q))
            {
                continue;
            }
            let active = topic.get().as_ref() == Some(&t.id);
            let id = t.id.clone();
            let g = t.group_id.clone();
            let cap = t.budget;
            let pin = t.pinned;
            let mut detail = view()
                .gap_2()
                .child(caption_text(format!(
                    "{} · {:?} · Lead @{} · {} tokens{}{}",
                    g,
                    topic_effective_status(t),
                    t.lead_bot_id,
                    t.budget_spent,
                    cap.map(|v| format!(" / {v}")).unwrap_or_default(),
                    if pin { " · Pinned" } else { "" }
                )))
                .child(btn(
                    "team-select-topic",
                    t.title.clone(),
                    active,
                    move || {
                        selected.set(Some(g.clone()));
                        topic.set(Some(id.clone()));
                        budget.set(cap.map(|v| v.to_string()).unwrap_or_default().into());
                        pinned.set(pin);
                        targets.set(SharedString::default());
                    },
                ));
            if active {
                if let Some(reason) = &t.conflict_or_anomaly {
                    detail = detail.child(body_text(reason.clone()))
                }
                for w in &t.workers {
                    detail = detail.child(caption_text(format!(
                        "@{} · {:?} · {}",
                        w.bot_id, w.status, w.called_by
                    )));
                }
                for p in posts {
                    let role = match p.kind {
                        TopicPostKind::Post => "Owner",
                        TopicPostKind::Call => "Specialist",
                        TopicPostKind::Verify => "Verification",
                        TopicPostKind::Synthesis if p.delivered => "Lead delivery",
                        TopicPostKind::Synthesis => "Prior lead evidence",
                    };
                    let mut line =
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(caption_text(format!(
                                "#{} · {role} · @{}{}",
                                p.seq,
                                p.author,
                                p.ref_seq
                                    .map(|n| format!(" · reply to #{n}"))
                                    .unwrap_or_default()
                            )));
                    if p.kind != TopicPostKind::Post
                        && let Some(a) = b
                            .agents
                            .iter()
                            .find(|a| a.id == p.author && a.standing != Standing::Archived)
                    {
                        line = line.child(chat(store, a.main.clone(), "Source"));
                    }
                    detail = detail.child(line).child(body_text(p.text.clone()));
                }
                let mut actions = view().flex_row().flex_wrap().gap_2();
                let options = |archived| Act::Options {
                    topic: t.id.clone(),
                    archived,
                    pinned: pin,
                    budget: cap,
                };
                actions = actions.child(item(
                    store,
                    if t.archived {
                        "Reopen"
                    } else {
                        "Archive topic"
                    },
                    options(!t.archived),
                ));
                if !t.archived
                    && let Some(group) = b.groups.iter().find(|g| g.id == t.group_id)
                {
                    for who in &group.members {
                        if who != &t.lead_bot_id {
                            actions = actions.child(item(
                                store,
                                format!("Lead → @{who}"),
                                Act::Lead {
                                    topic: t.id.clone(),
                                    bot: who.to_string(),
                                    revision: t.lead_revision,
                                },
                            ));
                        }
                    }
                }
                detail = detail.child(actions);
            }
            list = list.child(detail);
        }
        list
    });
    panel.child(topics).child(when(
        move || selected.get().is_some(),
        move || {
            view()
                .gap_2()
                .child(btn("team-new-topic", "New topic", false, move || {
                    topic.set(None);
                    pinned.set(false);
                    budget.set(SharedString::default())
                }))
                .child(field(
                    "team-targets",
                    "Assign to",
                    "First handle leads a new topic. Add @experts.",
                    targets,
                ))
                .child(field(
                    "team-body",
                    "Post",
                    "Goal, context, constraints and acceptance criteria",
                    message,
                ))
                .child(field(
                    "team-budget",
                    "Topic token limit",
                    "Leave blank for no topic limit",
                    budget,
                ))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .gap_2()
                        .child(btn(
                            "team-pin",
                            "Toggle pin & independent check",
                            false,
                            move || pinned.set(!pinned.get_untracked()),
                        ))
                        .child(caption_text(move || {
                            if pinned.get() { "Pinned" } else { "Standard" }
                        }))
                        .child(when(
                            move || topic.get().is_some(),
                            move || {
                                btn("team-options", "Apply settings", false, move || {
                                    if let Some(topic) = topic.get_untracked()
                                        && let Ok(budget) = limit(store, budget)
                                    {
                                        store.board_action(Act::Options {
                                            topic,
                                            pinned: pinned.get_untracked(),
                                            archived: false,
                                            budget,
                                        })
                                    }
                                })
                            },
                        ))
                        .child(btn("team-post", "Post to board", true, move || {
                            if let Some(group) = selected.get_untracked()
                                && let Ok(budget) = limit(store, budget)
                            {
                                let Ok(id) = BokiState::alloc_id("post") else {
                                    store.set_notice(Some("Could not allocate post ID".into()));
                                    return;
                                };
                                store.board_action(Act::Post {
                                    group,
                                    topic: topic.get_untracked(),
                                    action: id.to_string(),
                                    text: message.get_untracked().to_string(),
                                    targets: ids(targets),
                                    pinned: pinned.get_untracked(),
                                    budget,
                                });
                            }
                        })),
                )
        },
    ))
}
