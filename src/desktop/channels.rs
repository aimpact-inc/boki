//! Channels: where several bots work on a topic together. A channel lists its topics; a topic reads
//! like a chat.

use byok_bot_collaboration::rules::Standing;
use nsh_core::prelude::*;
use nsh_design::{
    ButtonSize, ButtonVariant, button, dropdown_menu, dropdown_menu_item, icon, sidebar_group,
    sidebar_group_label, toast_error,
};

use super::apps;
use super::bots::chief_pick;
use super::nav::{Editor, Nav, active_bots, bot_name, new_id, panel_btn, sidebar_btn};
use crate::board::{
    Board, BoardAction, ChannelRow, SimilarTopicCandidate, TopicPostKind, TopicPostRecord,
    TopicRow, TopicStatus, similar_topics, topic_effective_status, topic_mentions,
};
use crate::store::{DesktopTab, ThreadStatus};
use crate::trf;
use crate::ui::{
    Composer, ComposerIds, Line, MenuAction, Pick, StatusLook, bar, bar_title, btn, caption,
    column, composer, copy_icon, empty, face, icon_btn, icon_tile, label_strong, line_row,
    nav_item, notice, owner_bubble, pick_btn, prose, row_menu, say, status_glyph, thread_look, tr,
    when_at,
};

/// The look of a topic's state: the same as a chat's.
pub fn topic_look(status: TopicStatus) -> StatusLook {
    thread_look(match status {
        TopicStatus::NeedsYou => ThreadStatus::NeedsYou,
        TopicStatus::Failed => ThreadStatus::Failed,
        TopicStatus::Blocked => ThreadStatus::Blocked,
        TopicStatus::Working => ThreadStatus::Working,
        TopicStatus::Waiting => ThreadStatus::Waiting,
        TopicStatus::ReadyForReview => ThreadStatus::ReadyForReview,
        TopicStatus::Resolved | TopicStatus::Archived => ThreadStatus::Resolved,
    })
}

/// The channels in the sidebar.
pub fn channel_list(nav: Nav) -> impl IntoElement {
    let channels = computed(move || {
        nav.board.with(|b| {
            b.channels
                .iter()
                .filter(|g| !g.archived)
                .map(|g| (g.id.clone(), SharedString::from(g.name.clone())))
                .collect::<Vec<_>>()
        })
    });
    sidebar_group()
        .test_id("channel-list")
        .child(
            sidebar_group_label()
                .text(move || Some(tr("nav.channels")))
                .child(icon_btn(
                    "channel-new",
                    "plus",
                    "channels.new",
                    move || nav.busy(),
                    move || nav.editor.set(Some(Editor::Channel(None))),
                )),
        )
        .child(dynamic(move || {
            let channels = channels.get();
            untracked(move || {
                view()
                    .app_class("gap-0.5")
                    .children(channels.into_iter().map(|(id, name)| {
                        let (here, needs) = (id.clone(), id.clone());
                        nav_item(
                            "channel-row",
                            "hash",
                            move || name.clone(),
                            computed(move || {
                                nav.store.read(|s| s.desktop_tab == DesktopTab::Team)
                                    && nav.channel.with(|g| g.as_ref() == Some(&here))
                            }),
                            computed(move || {
                                nav.board.with(|b| {
                                    b.topics
                                        .iter()
                                        .filter(|t| {
                                            t.channel_id == needs
                                                && topic_effective_status(t)
                                                    == TopicStatus::NeedsYou
                                        })
                                        .count()
                                })
                            }),
                            move || nav.open_channel(Some(id.clone()), None),
                        )
                    }))
            })
        }))
}

pub fn channel_view(nav: Nav) -> impl IntoElement {
    let place = computed(move || {
        let id = nav.channel.get()?;
        let channel = nav
            .board
            .with(|b| b.channels.iter().find(|g| g.id == id).cloned())?;
        Some((channel, nav.topic.get()))
    });
    dynamic(move || {
        let place = place.get();
        untracked(move || match place {
            Some((channel, Some(topic))) => topic_page(nav, channel, topic).into_element(),
            Some((channel, None)) => channel_page(nav, channel).into_element(),
            None => view().into_element(),
        })
    })
}

fn channel_page(nav: Nav, channel: ChannelRow) -> impl IntoElement {
    let id = channel.id.clone();
    let edit = channel.clone();
    let about = channel.announcement.clone();
    let none = computed({
        let id = id.clone();
        move || {
            nav.board
                .with(|b| !b.topics.iter().any(|t| t.channel_id == id))
        }
    });
    view()
        .test_id("channel-screen")
        .flex_1()
        .child(
            bar()
                .child(sidebar_btn(nav))
                .child(bar_title(SharedString::from(format!("# {}", channel.name))))
                .child(chief_pick(nav, Some(channel.id)))
                .child(icon_btn(
                    "channel-edit",
                    "pencil",
                    "channels.edit",
                    move || nav.busy(),
                    move || nav.editor.set(Some(Editor::Channel(Some(edit.clone())))),
                ))
                .child(panel_btn(nav)),
        )
        .child(
            scroll()
                .keyboard_taps(KeyboardTaps::Handled)
                .app_class("flex-1")
                .child(
                    column("gap-4 py-6")
                        .child((!about.is_empty()).then(|| {
                            view()
                                .test_id("channel-announcement")
                                .child(caption(SharedString::from(about)))
                                .into_element()
                        }))
                        .child(when(
                            move || none.get(),
                            || empty("hash", "channels.empty", view()),
                        ))
                        .child(topic_list(nav, id)),
                ),
        )
        .child(
            column("gap-2 pb-5")
                .child(similar(nav))
                .child(post_box(nav, true)),
        )
}

fn topic_list(nav: Nav, channel: String) -> impl IntoElement {
    let topics = computed(move || {
        nav.board.with(|b| {
            let mut topics: Vec<_> = b
                .topics
                .iter()
                .filter(|t| t.channel_id == channel)
                .cloned()
                .collect();
            topics.sort_by_key(|t| {
                (
                    t.archived,
                    topic_effective_status(t) != TopicStatus::NeedsYou,
                    !t.pinned,
                    std::cmp::Reverse(t.changed_seq),
                )
            });
            topics
        })
    });
    dynamic(move || {
        let topics = topics.get();
        let tag = nav.tag.get();
        let all = nav.archived.get();
        let put_away = topics.iter().filter(|t| t.archived).count();
        let tags: std::collections::BTreeSet<_> =
            topics.iter().flat_map(|t| t.tags.iter().cloned()).collect();
        untracked(move || {
            view()
                .test_id("channel-topics")
                .app_class("gap-3")
                .child((!tags.is_empty()).then(|| {
                    view()
                        .app_class("flex-row flex-wrap gap-1")
                        .children(tags.into_iter().map(|name| {
                            let on = tag.as_ref() == Some(&name);
                            let title = format!("#{name}");
                            button()
                                .test_id("topic-tag")
                                .size(ButtonSize::Xs)
                                .variant(if on {
                                    ButtonVariant::Secondary
                                } else {
                                    ButtonVariant::Ghost
                                })
                                .on_press(move |_: &()| {
                                    nav.tag.set((!on).then(|| name.clone()));
                                })
                                .child(text(title))
                        }))
                        .into_element()
                }))
                .child(
                    view().app_class("-mx-2 gap-0.5").children(
                        topics
                            .into_iter()
                            .filter(|t| {
                                (all || !t.archived)
                                    && nav.tag.with(|tag| {
                                        tag.as_ref().is_none_or(|tag| t.tags.contains(tag))
                                    })
                            })
                            .map(|t| topic_row(nav, t)),
                    ),
                )
                .child((put_away > 0).then(|| {
                    view()
                        .app_class("flex-row")
                        .child(btn(
                            "channel-archived",
                            move || {
                                if all {
                                    tr("channels.hideArchived")
                                } else {
                                    trf!("channels.archived", count = put_away)
                                }
                            },
                            ButtonVariant::Ghost,
                            false,
                            move || nav.archived.set(!nav.archived.get_untracked()),
                        ))
                        .into_element()
                }))
        })
    })
}

fn topic_row(nav: Nav, topic: TopicRow) -> impl IntoElement {
    let id = topic.id.clone();
    let title = SharedString::from(topic.title.clone());
    let look = topic_look(topic_effective_status(&topic));
    let (lead, replies) = nav.board.with(|b| {
        (
            bot_name(b, topic.lead_bot_id.as_str()),
            b.posts
                .iter()
                .filter(|p| p.topic_id == topic.id && p.kind != TopicPostKind::Post)
                .count(),
        )
    });
    let summary = (!topic.summary.is_empty() && topic.summary != topic.title)
        .then(|| SharedString::from(topic.summary.clone()));
    line_row(
        "topic-row",
        Line {
            title: computed(move || title.clone()),
            detail: computed(move || {
                summary
                    .clone()
                    .unwrap_or_else(|| format!("{lead} · {}", look.word()).into())
            }),
            look: computed(move || look),
            unread: computed(move || topic.changed_seq > topic.viewed_seq),
            selected: computed(|| false),
        },
        false,
        icon_tile(if topic.pinned {
            "star"
        } else {
            "message-square"
        }),
        view().child((replies > 0).then(|| {
            view()
                .app_class("flex-row items-center gap-1")
                .child(
                    icon()
                        .name("reply")
                        .size(12.0)
                        .icon_class("text-muted-foreground"),
                )
                .child(caption(replies.to_string()))
                .into_element()
        })),
        move || nav.open_channel(nav.channel.get_untracked(), Some(id.clone())),
    )
}

/// Topics like the one being written, so that it is not started twice.
fn similar(nav: Nav) -> impl IntoElement {
    let found = computed(move || {
        let draft = nav.draft.get();
        if draft.chars().count() < 6 {
            return Vec::new();
        }
        let channel = nav.channel.get();
        let candidates = nav.board.with(|b| {
            b.topics
                .iter()
                .filter(|t| Some(&t.channel_id) == channel.as_ref())
                .map(|t| SimilarTopicCandidate {
                    topic_id: t.id.clone(),
                    title: t.title.clone(),
                    first_post: b
                        .posts
                        .iter()
                        .find(|p| p.topic_id == t.id)
                        .map(|p| p.text.clone())
                        .unwrap_or_default(),
                    archived: t.archived,
                    at: t.updated_at,
                })
                .collect::<Vec<_>>()
        });
        similar_topics(&candidates, &draft)
            .into_iter()
            .map(|t| (t.topic_id.clone(), t.title.clone()))
            .collect::<Vec<_>>()
    });
    dynamic(move || {
        let found = found.get();
        view()
            .app_class("flex-row flex-wrap gap-1.5")
            .children(found.into_iter().map(|(id, title)| {
                button()
                    .test_id("similar-topic")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .app_class("max-w-80 rounded-full")
                    .on_press(move |_: &()| nav.open_topic(&id))
                    .child(icon().name("arrow-up-right").size(12.0))
                    .child(text(title).app_class("min-w-0 shrink line-clamp-1"))
            }))
    })
}

fn topic_page(nav: Nav, channel: ChannelRow, id: String) -> impl IntoElement {
    let topic = computed(move || {
        nav.board
            .with(|b| b.topics.iter().find(|t| t.id == id).cloned())
    });
    let posts = computed(move || {
        let id = topic.with(|t| t.as_ref().map(|t| t.id.clone()));
        nav.board.with(|b| {
            b.posts
                .iter()
                .filter(|p| Some(&p.topic_id) == id.as_ref())
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let open = computed(move || topic.with(|t| t.as_ref().is_some_and(|t| !t.archived)));
    let trouble =
        computed(move || topic.with(|t| t.as_ref().and_then(|t| t.conflict_or_anomaly.clone())));
    let channel_id = channel.id;
    view()
        .test_id("topic-screen")
        .flex_1()
        .child(
            bar()
                .child(sidebar_btn(nav))
                .child(icon_btn(
                    "topic-back",
                    "chevron-left",
                    "action.back",
                    false,
                    move || nav.open_channel(Some(channel_id.clone()), None),
                ))
                .child(bar_title(move || {
                    topic.with(|t| {
                        SharedString::from(t.as_ref().map(|t| t.title.clone()).unwrap_or_default())
                    })
                }))
                .child(dynamic(move || match topic.get() {
                    Some(topic) => untracked(move || topic_tools(nav, topic).into_element()),
                    None => view().into_element(),
                }))
                .child(panel_btn(nav)),
        )
        .child(workers(nav, topic))
        .child(
            list(
                move || posts.with(Vec::len),
                move |at| {
                    let post = computed(move || posts.with(|p| p.get(at.index()).cloned()));
                    column("").child(dynamic(move || match post.get() {
                        Some(p) => untracked(move || post_view(nav, p)),
                        None => view().into_element(),
                    }))
                },
            )
            .test_id("topic-posts")
            .key_at(move |i| posts.with(|p| p[i].seq.to_string()))
            .estimated_item_size(px(96.0))
            .row_gap(px(20.0))
            .content_padding_y(px(20.0))
            .follow_end(Some(px(120.0)))
            .flex_1(),
        )
        .child(
            column("gap-3 pb-5")
                .child(when(
                    move || trouble.with(Option::is_some),
                    move || {
                        notice(
                            "topic-trouble",
                            "triangle-alert",
                            true,
                            move || trouble.with(|t| t.as_deref().map(say).unwrap_or_default()),
                            view(),
                        )
                    },
                ))
                .child(when(move || open.get(), move || post_box(nav, false))),
        )
}

fn topic_tools(nav: Nav, topic: TopicRow) -> impl IntoElement {
    let lead = nav.board.with(|b| bot_name(b, topic.lead_bot_id.as_str()));
    let picks = nav.board.with(|b| {
        active_bots(b)
            .map(|a| {
                let action = BoardAction::Lead {
                    topic: topic.id.clone(),
                    bot: a.id.clone(),
                    revision: topic.lead_revision,
                };
                Pick::choice(
                    a.name.clone(),
                    a.id == topic.lead_bot_id.as_str(),
                    move || {
                        nav.act(action.clone());
                    },
                )
            })
            .collect()
    });
    let set = |pinned: bool, archived: bool| {
        let action = BoardAction::Options {
            topic: topic.id.clone(),
            pinned,
            archived,
            budget: topic.budget,
        };
        move || nav.act(action.clone())
    };
    let limited = topic.clone();
    let held = move || nav.busy();
    view()
        .app_class("flex-row items-center gap-1")
        .child(pick_btn(
            "topic-lead",
            true,
            trf!("topics.lead", name = lead),
            picks,
        ))
        .child(row_menu(
            "topic-menu",
            move || tr("action.more"),
            vec![
                MenuAction::new(
                    "topic-pin",
                    if topic.pinned {
                        "topics.unpin"
                    } else {
                        "topics.pin"
                    },
                    "star",
                    set(!topic.pinned, topic.archived),
                )
                .disabled(held),
                MenuAction::new("topic-budget-menu", "topics.limit", "gauge", move || {
                    nav.editor
                        .set(Some(Editor::Limit(Box::new(limited.clone()))));
                })
                .disabled(held),
                MenuAction::new(
                    "topic-archive",
                    if topic.archived {
                        "topics.reopen"
                    } else {
                        "topics.archive"
                    },
                    if topic.archived {
                        "rotate-ccw"
                    } else {
                        "archive"
                    },
                    set(topic.pinned, !topic.archived),
                )
                .disabled(held),
            ],
        ))
}

/// The bots on a topic and how far each is; a press shows the chat it works in.
fn workers(nav: Nav, topic: Memo<Option<TopicRow>>) -> impl IntoElement {
    let on_it = computed(move || {
        nav.board.with(|b| {
            topic.with(|t| {
                let Some(t) = t else { return Vec::new() };
                b.agents
                    .iter()
                    .filter_map(|a| {
                        let worker = t.workers.iter().rev().find(|w| w.bot_id.as_str() == a.id)?;
                        Some((
                            SharedString::from(a.id.clone()),
                            SharedString::from(a.name.clone()),
                            a.main.clone(),
                            worker.status,
                            a.standing == Standing::Archived,
                        ))
                    })
                    .collect()
            })
        })
    });
    dynamic(move || {
        let on_it = on_it.get();
        if on_it.is_empty() {
            return view().into_element();
        }
        column("flex-row flex-wrap gap-1.5 pt-3")
            .children(on_it.into_iter().map(|(id, name, main, status, gone)| {
                let look = topic_look(status);
                let spoken = SharedString::from(format!("{name}, {}", look.word()));
                button()
                    .test_id("topic-worker")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .app_class("rounded-full pl-1.5")
                    .disabled(gone)
                    .accessibility_label(Some(spoken))
                    .on_press(move |_: &()| beside(nav, &main))
                    .child(face(id, true))
                    .child(text(name))
                    .child(status_glyph(move || look))
            }))
            .into_element()
    })
}

/// Shows a bot's own chat beside the topic.
fn beside(nav: Nav, thread: &str) {
    nav.store.select_thread(thread);
    nav.reports.hide();
    nav.profile.set(None);
    nav.inspect.set(true);
}

fn post_view(nav: Nav, post: TopicPostRecord) -> AnyElement {
    if post.kind == TopicPostKind::Post {
        let to = nav
            .board
            .with(|b| names(b, post.targets.iter().map(|id| id.as_str())));
        return owner_bubble(
            SharedString::from(post.text),
            computed(move || (!to.is_empty()).then(|| trf!("topics.to", names = to.clone()))),
        )
        .into_element();
    }
    let (name, main) = nav.board.with(|b| {
        (
            bot_name(b, &post.author),
            b.agents
                .iter()
                .find(|a| a.id == post.author && a.standing != Standing::Archived)
                .map(|a| a.main.clone()),
        )
    });
    let result = post.kind == TopicPostKind::Synthesis && post.delivered;
    let role = match post.kind {
        TopicPostKind::Verify => Some("topics.checked"),
        TopicPostKind::Synthesis if post.delivered => Some("topics.result"),
        TopicPostKind::Synthesis => Some("topics.notes"),
        _ => None,
    };
    let detail = move || {
        let at = when_at(post.at);
        role.map_or_else(
            || at.clone(),
            |role| SharedString::from(format!("{} · {at}", tr(role))),
        )
    };
    let words = SharedString::from(if post.text.is_empty() {
        tr("topics.noAnswer").to_string()
    } else {
        post.text
    });
    let copied = words.clone();
    let identity = if result {
        crate::connectors::documents::report_id(&post.topic_id, &post.author)
    } else {
        format!("board/{}/{}/{}", post.topic_id, post.author, post.seq)
    };
    view()
        .test_id("topic-post")
        .app_class("flex-row items-start gap-3")
        .child(
            view()
                .app_class("pt-0.5")
                .child(face(SharedString::from(post.author), false)),
        )
        .child(
            view()
                .app_class("min-w-0 flex-1 gap-1")
                .child(
                    view()
                        .app_class("flex-row items-center gap-2")
                        .child(label_strong(name))
                        .child(caption(detail)),
                )
                .child(prose(words.clone(), None))
                .child(
                    view()
                        .app_class("-ml-2 flex-row items-center")
                        .child(copy_icon("message-copy", copied))
                        .child(apps::save_menu(identity, result.then_some(post.seq), words))
                        .child(main.map(|main| {
                            icon_btn(
                                "topic-source",
                                "messages-square",
                                "topics.source",
                                false,
                                move || beside(nav, &main),
                            )
                            .into_element()
                        })),
                ),
        )
        .into_element()
}

fn names<'a>(board: &Board, ids: impl Iterator<Item = &'a str>) -> String {
    ids.map(|id| bot_name(board, id).to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Who hears what is being written: the bots it names, else the ones already on the topic, else
/// Boki.
fn recipients(nav: Nav) -> Memo<SharedString> {
    computed(move || {
        let draft = nav.draft.get();
        let topic = nav.topic.get();
        nav.board.with(|b| {
            let named = topic_mentions(&draft, &b.agents);
            if !named.is_empty() {
                return names(b, named.iter().map(|id| id.as_str())).into();
            }
            let topic = b.topics.iter().find(|t| Some(&t.id) == topic.as_ref());
            active_bots(b)
                .filter(|a| match topic {
                    Some(t) => {
                        a.id == t.lead_bot_id.as_str()
                            || t.bot_roots.keys().any(|id| id.as_str() == a.id)
                    }
                    None => a.id == "boki",
                })
                .map(|a| a.name.clone())
                .collect::<Vec<_>>()
                .join(", ")
                .into()
        })
    })
}

/// The box that starts a topic (`fresh`) or answers in one.
fn post_box(nav: Nav, fresh: bool) -> impl IntoElement {
    let to = recipients(nav);
    let write = move |next: SharedString| {
        nav.draft.set(next);
        nav.post_id.set(None);
    };
    composer(
        Composer {
            ids: ComposerIds {
                input: "channel-composer-input",
                send: "channel-send",
                stop: "channel-stop",
            },
            placeholder: computed(move || {
                tr(if fresh {
                    "channels.placeholder"
                } else {
                    "topics.placeholder"
                })
            }),
            draft: computed(move || nav.draft.get()),
            loaded: computed(|| false),
            disabled: computed(move || nav.busy()),
            running: computed(|| false),
            on_change: write,
            on_send: move || {
                let Some(channel) = nav.channel.get_untracked() else {
                    return;
                };
                if to.with_untracked(|to| to.is_empty()) {
                    toast_error(tr("channels.nobody"));
                    return;
                }
                // The same post keeps its name until it is written over, so that it lands once.
                let id = match nav
                    .post_id
                    .get_untracked()
                    .map_or_else(|| new_id("post"), Ok)
                {
                    Ok(id) => id,
                    Err(err) => {
                        toast_error(say(err));
                        return;
                    }
                };
                nav.post_id.set(Some(id.clone()));
                nav.act(BoardAction::Post {
                    channel,
                    topic: nav.topic.get_untracked(),
                    action: id,
                    text: nav.draft.get_untracked().to_string(),
                    targets: vec![],
                    budget: None,
                    pinned: false,
                });
            },
            on_stop: Box::new(|| {}),
            on_key: Box::new(|_| {}),
        },
        view(),
        view()
            .app_class("min-w-0 flex-1 flex-row items-center gap-1")
            .child(mention_btn(nav, write))
            .child(when(
                move || to.with(|to| !to.is_empty()),
                move || {
                    view()
                        .app_class("min-w-0 flex-1")
                        .child(caption(move || trf!("topics.to", names = to.get())))
                },
            )),
        view(),
    )
}

fn mention_btn(nav: Nav, write: impl Fn(SharedString) + Copy + 'static) -> impl IntoElement {
    let bots = computed(move || {
        nav.board.with(|b| {
            active_bots(b)
                .map(|a| (a.id.clone(), a.name.clone()))
                .collect::<Vec<_>>()
        })
    });
    dynamic(move || {
        let mut menu = dropdown_menu().trigger(
            button()
                .test_id("channel-mention")
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconSm)
                .accessibility_label(move || Some(tr("channels.mention")))
                .child(icon().name("at-sign").size(16.0)),
        );
        for (id, name) in bots.get() {
            menu = menu.child(
                dropdown_menu_item()
                    .label(name.clone())
                    .leading(face(SharedString::from(id), true))
                    .on_select(move |_: &()| {
                        let draft = nav.draft.get_untracked();
                        let gap = if draft.is_empty() || draft.ends_with(char::is_whitespace) {
                            ""
                        } else {
                            " "
                        };
                        write(format!("{draft}{gap}@{name} ").into());
                    }),
            );
        }
        menu
    })
}
