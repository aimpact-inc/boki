//! GroupList, GroupScreen and TopicBudget from the BYOK desktop example.
use super::team::{Editor, Nav, chief_menu, new_id, show_inspector, toggle};
use crate::{
    board::{
        Board, BoardAction as Act, GroupRow, SimilarTopicCandidate, TopicPostKind, TopicRow,
        TopicStatus, similar_topics, topic_effective_status, topic_mentions,
    },
    ui::*,
};
use byok_bot_collaboration::rules::Standing;
use nsh_base::theme;
use nsh_core::prelude::*;
use nsh_design::{
    AvatarSize, ButtonSize, ButtonVariant, ItemSize, ItemVariant, avatar, button, dropdown_menu,
    dropdown_menu_item, icon, input_group, input_group_addon, input_group_textarea, item_box,
    scroll_area, toast_error,
};

pub(super) fn rail(nav: Nav) -> impl IntoElement {
    view()
        .test_id("group-list")
        .max_h(px(240.))
        .pb_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .pl_4()
                .pr_3()
                .child(caption_text(crate::ui::locale::l("Groups")))
                .child(icon_action(
                    "group-new",
                    "plus",
                    crate::ui::locale::l("New group"),
                    move || nav.busy(),
                    move || nav.editor.set(Some(Editor::Group(None))),
                )),
        )
        .child(
            scroll_area()
                .content_class("px-2 gap-0.5")
                .child(dynamic(move || {
                    let board = nav.board.get();
                    let mut rows = view();
                    if board.groups.is_empty() {
                        return rows.child(
                            view()
                                .px_2()
                                .child(caption_text(crate::ui::locale::l("No groups yet"))),
                        );
                    }
                    for g in board.groups {
                        let n = board
                            .topics
                            .iter()
                            .filter(|t| t.group_id == g.id && !t.archived)
                            .count();
                        let selected = nav.group.get().as_ref() == Some(&g.id)
                            && nav
                                .store
                                .read(|s| s.desktop_tab == crate::store::DesktopTab::Team);
                        rows = rows.child(
                            nsh_base::button()
                                .test_id("group-row")
                                .accessibility_label(g.name.clone())
                                .selected(selected)
                                .app_class(item_box(
                                    ItemVariant::Default,
                                    ItemSize::Sm,
                                    true,
                                    selected,
                                    false,
                                ))
                                .on_press(move || nav.open_group(Some(g.id.clone()), None))
                                .child(icon().name("hash").size(18.))
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .child(
                                            text(g.name)
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .app_class("line-clamp-1"),
                                        )
                                        .child(caption_text(if n == 1 {
                                            crate::ui::locale::l("1 topic").to_owned()
                                        } else {
                                            crate::ui::locale::local_format!(
                                                "{n} topics",
                                                "{n} 个话题",
                                                "{n} 個話題"
                                            )
                                        })),
                                ),
                        );
                    }
                    rows
                })),
        )
}

pub(super) fn screen(nav: Nav) -> impl IntoElement {
    let route = computed(move || {
        let id = nav.group.get()?;
        nav.board.with(|b| {
            b.groups
                .iter()
                .find(|g| g.id == id)
                .map(|g| (g.clone(), nav.topic.get()))
        })
    });
    dynamic(move || {
        let entry = route.get();
        untracked(move || match entry {
            Some((group, Some(id))) => topic(nav, group, id).into_element(),
            Some((group, None)) => topics(nav, group).into_element(),
            None => view()
                .p_4()
                .child(caption_text(crate::ui::locale::l("Group unavailable")))
                .into_element(),
        })
    })
}

fn topics(nav: Nav, g: GroupRow) -> impl IntoElement {
    let id = g.id.clone();
    let edit = g.clone();
    let mut content = view().app_class("w-full max-w-3xl self-center px-6 py-5 gap-5");
    if !g.announcement.is_empty() {
        content = content.child(
            view()
                .test_id("group-announcement")
                .app_class("flex-row items-center gap-2 rounded-xl bg-muted px-4 py-3")
                .child(icon().name("info").size(16.))
                .child(body_text(g.announcement)),
        );
    }
    view()
        .test_id("group-screen")
        .flex_1()
        .child(
            view()
                .h(px(52.))
                .flex_row()
                .items_center()
                .gap_2()
                .px_3()
                .child(toggle(nav))
                .child(icon().name("hash").size(16.))
                .child(
                    view().flex_1().min_w(px(0.)).child(
                        text(g.name)
                            .font_weight(FontWeight::MEDIUM)
                            .app_class("line-clamp-1"),
                    ),
                )
                .child(chief_menu(nav, Some(g.id)))
                .child(icon_action(
                    "group-edit",
                    "pencil",
                    crate::ui::locale::l("Edit group"),
                    false,
                    move || nav.editor.set(Some(Editor::Group(Some(edit.clone())))),
                ))
                .child(show_inspector(nav)),
        )
        .child(
            scroll()
                .flex_1()
                .keyboard_taps(KeyboardTaps::Handled)
                .child(
                    content
                        .child(composer(nav, true))
                        .child(dynamic(move || topic_list(nav, &id))),
                ),
        )
}

fn topic_list(nav: Nav, id: &str) -> impl IntoElement + use<> {
    let b = nav.board.get();
    let mut topics = b
        .topics
        .iter()
        .filter(|t| t.group_id == id)
        .collect::<Vec<_>>();
    topics.sort_by_key(|t| {
        (
            t.archived,
            topic_effective_status(t) != TopicStatus::NeedsYou,
            !t.pinned,
            std::cmp::Reverse(t.changed_seq),
        )
    });
    let mut list = view()
        .test_id("group-topics")
        .gap_2()
        .child(section_heading(crate::ui::locale::l("Topics"), 2));
    if topics.is_empty() {
        return list.child(caption_text(crate::ui::locale::l(
            "Start the first topic above. Type @ to bring in a bot.",
        )));
    }
    let mut tags = view().flex_row().flex_wrap().gap_1();
    for tag in topics
        .iter()
        .flat_map(|t| t.tags.iter().cloned())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let active = nav.tag.get().as_ref() == Some(&tag);
        let label = format!("#{tag}");
        tags = tags.child(
            button()
                .size(ButtonSize::Xs)
                .variant(if active {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                })
                .on_press(move |_: &()| nav.tag.set((!active).then(|| tag.clone())))
                .child(label),
        );
    }
    list = list.child(tags);
    let mut archived = 0;
    for t in topics {
        if nav.tag.get().is_some_and(|tag| !t.tags.contains(&tag)) {
            continue;
        }
        if t.archived {
            archived += 1;
            if !nav.archived.get() {
                continue;
            }
        }
        let gid = t.group_id.clone();
        let tid = t.id.clone();
        let mut row = nsh_base::button()
            .test_id("topic-row")
            .accessibility_label(t.title.clone())
            .app_class(item_box(
                ItemVariant::Default,
                ItemSize::Sm,
                true,
                false,
                false,
            ))
            .on_press(move || nav.open_group(Some(gid.clone()), Some(tid.clone())));
        if t.pinned {
            row = row.child(icon().name("star").size(14.));
        }
        let replies = b
            .posts
            .iter()
            .filter(|p| p.topic_id == t.id && p.kind != TopicPostKind::Post)
            .count();
        let status = topic_effective_status(t);
        let caption = match status {
            TopicStatus::NeedsYou => crate::ui::locale::l("Needs you"),
            TopicStatus::ReadyForReview => crate::ui::locale::l("Ready for review"),
            TopicStatus::Working => crate::ui::locale::l("Working"),
            TopicStatus::Archived => crate::ui::locale::l("Archived"),
            TopicStatus::Blocked => crate::ui::locale::l("Blocked"),
            TopicStatus::Failed => crate::ui::locale::l("Failed"),
            TopicStatus::Resolved => crate::ui::locale::l("Done"),
            TopicStatus::Waiting => crate::ui::locale::l("Waiting"),
        };
        let mut parts = view().flex_1().min_w(px(0.)).gap_1().child(
            text(t.title.clone())
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .app_class("line-clamp-1"),
        );
        if t.summary != t.title {
            parts = parts.child(
                text(t.summary.clone())
                    .text_sm()
                    .text_color(move || theme().muted_foreground)
                    .app_class("line-clamp-2"),
            )
        }
        let lead = bot_name(&b, t.lead_bot_id.as_str());
        list = list.child(
            row.child(parts.child(caption_text(crate::ui::locale::local_format!(
                "{lead} · {replies} replies",
                "{lead} · {replies} 条回复",
                "{lead} · {replies} 條回復"
            ))))
            .child(caption_text(caption)),
        );
    }
    if archived > 0 {
        list = list.child(action_button(
            "group-archived",
            crate::ui::locale::local_format!(
                "Archived ({archived})",
                "已归档（{archived}）",
                "已歸檔（{archived}）"
            ),
            ButtonVariant::Ghost,
            ButtonSize::Sm,
            Some("archive"),
            false,
            move || nav.archived.set(!nav.archived.get_untracked()),
        ))
    }
    list
}

fn bot_name(board: &Board, id: &str) -> String {
    board
        .agents
        .iter()
        .find(|a| a.id == id)
        .map(|a| a.name.clone())
        .unwrap_or_else(|| id.into())
}

fn topic(nav: Nav, g: GroupRow, id: String) -> impl IntoElement {
    let row = computed(move || {
        nav.board
            .with(|b| b.topics.iter().find(|t| t.id == id).cloned())
    });
    let gid = g.id;
    view().test_id("topic-screen").flex_1()
        .child(view().h(px(52.)).px_3().gap_2().items_center().flex_row()
            .child(toggle(nav))
            .child(action_button("topic-back",g.name,ButtonVariant::Ghost,ButtonSize::Sm,Some("chevron-left"),false,move||nav.open_group(Some(gid.clone()),None)))
            .child(view().flex_1().min_w(px(0.)).child(text(move||row.with(|t|t.as_ref().map(|v|v.title.clone()).unwrap_or_default())).font_weight(FontWeight::MEDIUM).text_sm().app_class("line-clamp-1")))
            .child(show_inspector(nav)))
        .child(scroll().flex_1().child(view().app_class("w-full max-w-3xl self-center px-6 py-4 gap-4")
            .child(dynamic(move||{
                let Some(t)=row.get() else{return view()};
                let board=nav.board.get();
                let mut stream=view().gap_4().child(topic_tools(nav,&t,&board));
                if let Some(warning)=t.conflict_or_anomaly{stream=stream.child(body_text(warning));}
                for p in board.posts.iter().filter(|p|p.topic_id==t.id){
                    if p.kind==TopicPostKind::Post{
                        let recipients=p.targets.iter().map(|id|bot_name(&board,id.as_str())).collect::<Vec<_>>().join(", ");
                        stream=stream.child(view().app_class("self-end max-w-xl rounded-xl bg-secondary px-4 py-3 gap-1").child(body_text(p.text.clone())).child(caption_text(crate::ui::locale::local_format!("To {recipients}","发给 {recipients}","發給 {recipients}"))));
                    }else{
                        let role=match p.kind{TopicPostKind::Verify=>crate::ui::locale::l("Verification"),TopicPostKind::Synthesis if p.delivered=>crate::ui::locale::l("Lead delivery"),TopicPostKind::Synthesis=>crate::ui::locale::l("Evidence only"),_=>crate::ui::locale::l("Specialist")};
                        let name=bot_name(&board,&p.author);
                        let mut head=view().flex_row().items_center().gap_2().child(avatar().name(name.clone()).size(AvatarSize::Xs))
                            .child(text(name).text_sm().font_weight(FontWeight::MEDIUM)).child(caption_text(format!("{role} · #{}",p.seq)));
                        if let Some(a)=board.agents.iter().find(|a|a.id==p.author && a.standing!=Standing::Archived){
                            let main=a.main.clone();
                            head=head.child(icon_action("topic-source","arrow-up-right",crate::ui::locale::l("Open source thread"),false,move||{nav.store.select_thread(&main);nav.inspect.set(true)}));
                        }
                        let report=p.kind==TopicPostKind::Synthesis && p.delivered;
                        let key=if report {crate::connectors::documents::report_id(&t.id,&p.author)} else {format!("board/{}/{}/{}",t.id,p.author,p.seq)};
                        stream=stream.child(view().gap_2().child(head).child(super::chat::markdown(key,report.then_some(p.seq),if p.text.is_empty(){crate::ui::locale::l("No answer. Check the source thread.").to_owned()}else{p.text.clone()}.into())));
                    }
                }
                stream
            }))))
        .child(when(move||row.with(|t|t.as_ref().is_some_and(|t|!t.archived)),move||view().app_class("w-full max-w-3xl self-center px-6 pb-4").child(composer(nav,false))))
}

fn topic_tools(nav: Nav, t: &TopicRow, b: &Board) -> impl IntoElement {
    let old = t.clone();
    let arch = t.clone();
    let pin = t.clone();
    let mut change = dropdown_menu().trigger(
        button()
            .test_id("topic-lead")
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Outline)
            .child(crate::ui::locale::local_format!(
                "Lead · {}",
                "话题负责人 · {}",
                "話題負責人 · {}",
                bot_name(b, t.lead_bot_id.as_str())
            ))
            .child(icon().name("chevron-down").size(14.)),
    );
    for a in &b.agents {
        if a.standing != Standing::Active || a.id == t.lead_bot_id.as_str() {
            continue;
        }
        let action = Act::Lead {
            topic: t.id.clone(),
            bot: a.id.clone(),
            revision: t.lead_revision,
        };
        change = change.child(
            dropdown_menu_item()
                .label(a.name.clone())
                .on_select(move |_: &()| nav.store.board_action(action.clone())),
        );
    }
    let toolbar = view()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap_2()
        .child(change)
        .child(action_button(
            "topic-budget-menu",
            crate::ui::locale::local_format!(
                "{}{} tokens",
                "{}{} 个 Token",
                "{}{} 個 Token",
                t.budget_spent,
                t.budget.map(|v| format!(" / {v}")).unwrap_or_default()
            ),
            ButtonVariant::Ghost,
            ButtonSize::Sm,
            Some("gauge"),
            false,
            move || nav.editor.set(Some(Editor::Budget(Box::new(old.clone())))),
        ))
        .child(action_button(
            "topic-pin",
            if t.pinned {
                crate::ui::locale::l("Unpin")
            } else {
                crate::ui::locale::l("Pin & verify")
            },
            ButtonVariant::Ghost,
            ButtonSize::Sm,
            Some("star"),
            false,
            move || {
                nav.store.board_action(Act::Options {
                    topic: pin.id.clone(),
                    pinned: !pin.pinned,
                    budget: pin.budget,
                    archived: pin.archived,
                })
            },
        ))
        .child(action_button(
            "topic-archive",
            if t.archived {
                crate::ui::locale::l("Reopen")
            } else {
                crate::ui::locale::l("Archive")
            },
            ButtonVariant::Ghost,
            ButtonSize::Sm,
            Some("archive"),
            false,
            move || {
                nav.store.board_action(Act::Options {
                    topic: arch.id.clone(),
                    pinned: arch.pinned,
                    archived: !arch.archived,
                    budget: arch.budget,
                })
            },
        ));
    let mut workers = view().flex_row().flex_wrap().gap_2();
    for a in &b.agents {
        if let Some(w) = t.workers.iter().rev().find(|w| w.bot_id.as_str() == a.id) {
            let id = a.main.clone();
            workers = workers.child(action_button(
                "topic-worker",
                format!("{} · {:?}", a.name, w.status),
                ButtonVariant::Secondary,
                ButtonSize::Xs,
                None,
                a.standing == Standing::Archived,
                move || {
                    nav.store.select_thread(&id);
                    nav.inspect.set(true)
                },
            ));
        }
    }
    view().gap_2().child(toolbar).child(workers)
}

fn composer(nav: Nav, fresh: bool) -> impl IntoElement {
    let to = computed(move || {
        let b = nav.board.get();
        let mentions = topic_mentions(&nav.draft.get(), &b.agents);
        let names = if mentions.is_empty() {
            if let Some(t) = b
                .topics
                .iter()
                .find(|t| Some(&t.id) == nav.topic.get().as_ref())
            {
                b.agents
                    .iter()
                    .filter(|a| {
                        a.standing == Standing::Active
                            && (a.id == t.lead_bot_id.as_str()
                                || t.bot_roots.keys().any(|id| id.as_str() == a.id))
                    })
                    .map(|a| a.name.clone())
                    .collect::<Vec<_>>()
            } else {
                b.agents
                    .iter()
                    .filter(|a| a.id == "boki" && a.standing == Standing::Active)
                    .map(|a| a.name.clone())
                    .collect()
            }
        } else {
            mentions
                .iter()
                .map(|id| bot_name(&b, id.as_str()))
                .collect()
        };
        SharedString::from(names.join(", "))
    });
    let suggestions = when(
        move || fresh && nav.draft.with(|s| s.chars().count() >= 6),
        move || {
            dynamic(move || {
                let group = nav.group.get();
                let candidates = nav.board.with(|b| {
                    b.topics
                        .iter()
                        .filter(|t| Some(&t.group_id) == group.as_ref())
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
                let mut rows = view();
                for similar in similar_topics(&candidates, &nav.draft.get()) {
                    let g = group.clone();
                    rows = rows.child(action_button(
                        "similar-topic",
                        crate::ui::locale::local_format!(
                            "Related · {}",
                            "相关话题 · {}",
                            "相關話題 · {}",
                            similar.title
                        ),
                        ButtonVariant::Ghost,
                        ButtonSize::Sm,
                        None,
                        false,
                        move || nav.open_group(g.clone(), Some(similar.topic_id.clone())),
                    ))
                }
                rows
            })
        },
    );
    view()
        .gap_1()
        .child(
            input_group()
                .app_class("rounded-2xl")
                .child(
                    input_group_textarea()
                        .test_id("group-composer-input")
                        .accessibility_label(crate::ui::locale::l("Post to group"))
                        .placeholder(if fresh {
                            crate::ui::locale::l("Start a topic. Type @ to call a bot.")
                        } else {
                            crate::ui::locale::l("Reply to this topic…")
                        })
                        .value(move || Some(nav.draft.get()))
                        .disabled(move || nav.busy())
                        .on_change(move |s: &SharedString| {
                            nav.draft.set(s.clone());
                            nav.post_id.set(None);
                        }),
                )
                .child(
                    input_group_addon().child(
                        view()
                            .flex_1()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(dynamic(move || {
                                let mut menu = dropdown_menu().trigger(
                                    button()
                                        .test_id("group-mention")
                                        .variant(ButtonVariant::Ghost)
                                        .size(ButtonSize::IconXs)
                                        .accessibility_label(crate::ui::locale::l("Mention a bot"))
                                        .child("@"),
                                );
                                for a in nav
                                    .board
                                    .get()
                                    .agents
                                    .into_iter()
                                    .filter(|a| a.standing == Standing::Active)
                                {
                                    let name = a.name;
                                    menu = menu.child(
                                        dropdown_menu_item()
                                            .label(name.clone())
                                            .leading(
                                                avatar().size(AvatarSize::Xs).name(name.clone()),
                                            )
                                            .on_select(move |_: &()| {
                                                nav.draft.update(|d| {
                                                    let sep = if d.is_empty()
                                                        || d.ends_with(char::is_whitespace)
                                                    {
                                                        ""
                                                    } else {
                                                        " "
                                                    };
                                                    *d = format!("{d}{sep}@{name} ").into()
                                                });
                                                nav.post_id.set(None);
                                            }),
                                    )
                                }
                                menu
                            }))
                            .child(
                                view().flex_1().min_w(px(0.)).child(
                                    text(move || {
                                        crate::ui::locale::local_format!(
                                            "To {}",
                                            "发给 {}",
                                            "發給 {}",
                                            to.get()
                                        )
                                    })
                                    .text_xs()
                                    .text_color(move || theme().muted_foreground)
                                    .app_class("line-clamp-1"),
                                ),
                            )
                            .child(action_button(
                                "group-send",
                                if fresh {
                                    crate::ui::locale::l("Post")
                                } else {
                                    crate::ui::locale::l("Reply")
                                },
                                ButtonVariant::Default,
                                ButtonSize::Sm,
                                Some("arrow-up"),
                                move || {
                                    nav.busy()
                                        || nav.draft.with(|s| s.trim().is_empty())
                                        || to.get().is_empty()
                                },
                                move || {
                                    let Some(group) = nav.group.get_untracked() else {
                                        return;
                                    };
                                    let id = match nav.post_id.get_untracked() {
                                        Some(v) => v,
                                        None => match new_id("post") {
                                            Ok(v) => v,
                                            Err(e) => {
                                                toast_error(e);
                                                return;
                                            }
                                        },
                                    };
                                    nav.post_id.set(Some(id.clone()));
                                    nav.store.board_action(Act::Post {
                                        group,
                                        topic: nav.topic.get_untracked(),
                                        action: id,
                                        text: nav.draft.get_untracked().to_string(),
                                        targets: vec![],
                                        budget: None,
                                        pinned: false,
                                    });
                                },
                            )),
                    ),
                ),
        )
        .child(suggestions)
}
