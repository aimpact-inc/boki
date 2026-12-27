//! Pure Rust composition of the desktop-bot-app ShellSidebar and resizable columns.
use super::{chat, groups, inbox, remote, tab_test_id, workbench};
use crate::{
    board::{Agent, Board, BoardAction as Act, BoardScope},
    store::{BokiState, BokiStore, DesktopTab},
    ui::*,
};
use byok_bot_collaboration::rules::Standing;
use nsh_base::theme;
use nsh_core::element::{LinkedSignal, linked_signal};
use nsh_core::prelude::*;
use nsh_design::{
    AvatarSize, ButtonSize, ButtonVariant, InputGroupAddonAlign, ItemSize, ItemVariant,
    ResizableDirection, avatar, button, dialog, dialog_body, dialog_footer, dialog_header,
    dialog_title, dropdown_menu, dropdown_menu_item, icon, input_group, input_group_addon,
    input_group_input, item_box, resizable_panel, resizable_panel_group, toast_error,
};

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Editor {
    Bot(Option<Agent>),
    Group(Option<crate::board::GroupRow>),
    Thread(String),
    Archive(Agent),
    Budget(Box<crate::board::TopicRow>),
}
#[derive(Copy, Clone)]
pub(super) struct Nav {
    pub reports: super::reports::Desk,
    pub store: BokiStore,
    pub board: Memo<Board>,
    pub group: Signal<Option<String>>,
    pub topic: Signal<Option<String>>,
    pub inspect: Signal<bool>,
    pub browser: LinkedSignal<bool>,
    pub editor: Signal<Option<Editor>>,
    pub sidebar: Signal<bool>,
    pub draft: Signal<SharedString>,
    pub tag: Signal<Option<String>>,
    pub archived: Signal<bool>,
    pub post_id: Signal<Option<String>>,
}
impl Nav {
    pub fn open_group(self, g: Option<String>, t: Option<String>) {
        self.group.set(g);
        self.topic.set(t);
        self.draft.set(SharedString::default());
        self.post_id.set(None);
        self.tag.set(None);
        self.store.set_desktop_tab(DesktopTab::Team)
    }
    pub fn start(self, id: &str) {
        self.store.select_thread(id);
        self.store.set_desktop_tab(DesktopTab::Chat)
    }
    pub fn active(self) -> Option<Agent> {
        let tid = self.store.read(|s| s.active_thread_id.clone());
        self.board.with(|b| {
            b.agents
                .iter()
                .find(|a| a.main == tid.as_ref() || b.thread_bots.get(tid.as_ref()) == Some(&a.id))
                .cloned()
        })
    }
    pub fn busy(self) -> bool {
        self.store
            .read(|s| s.board_busy || s.maintenance_lock.blocks_mutations())
    }
}
pub(super) fn new_id(prefix: &str) -> Result<String, &'static str> {
    BokiState::alloc_id(prefix).map(|s| s.to_string())
}

pub fn shell(store: BokiStore, quick: Signal<bool>) -> impl IntoElement {
    let tab = computed(move || store.read(|s| s.desktop_tab));
    let nav = Nav {
        reports: super::reports::Desk::install(store),
        store,
        board: computed(move || store.read(|s| s.board.clone())),
        group: signal(None),
        topic: signal(None),
        inspect: signal(false),
        browser: linked_signal(move || {
            let _ = tab.get();
            false
        }),
        editor: signal(None),
        sidebar: signal(true),
        draft: signal(SharedString::default()),
        tag: signal(None),
        archived: signal(false),
        post_id: signal(None),
    };
    let settings = computed(move || !matches!(tab.get(), DesktopTab::Chat | DesktopTab::Team));
    let receipt = computed(move || store.read(|s| s.board_reply.clone()));
    effect(move || {
        let Some(result) = receipt.get() else { return };
        untracked(move || {
            nav.reports
                .receipt(result.as_ref().ok().map(|v| v.as_str()));
            store.update(|s| s.board_reply = None);
            let id = match result {
                Err(e) => {
                    toast_error(e);
                    return;
                }
                Ok(id) => id,
            };
            match nav.editor.get_untracked() {
                Some(Editor::Bot(_)) => {
                    if let Some(a) = nav.board.get_untracked().agents.iter().find(|a| a.id == id) {
                        nav.start(&a.main)
                    }
                }
                Some(Editor::Thread(_)) => nav.start(&id),
                Some(Editor::Group(_)) => nav.open_group(Some(id), None),
                Some(Editor::Archive(_)) => nav.open_group(None, None),
                None if nav.post_id.get_untracked().is_some()
                    && nav.board.get_untracked().topics.iter().any(|t| t.id == id) =>
                {
                    nav.open_group(nav.group.get_untracked(), Some(id));
                }
                _ => {}
            }
            nav.editor.set(None);
        })
    });
    on_key("mod+b", move |_| {
        if !nav.reports.editing() {
            nav.sidebar.set(!nav.sidebar.get_untracked())
        }
    });
    on_key("mod+n", move |_| nav.editor.set(Some(Editor::Bot(None))));
    let pane = move || {
        dynamic(move || {
            let current = tab.get();
            let _ = nsh_core::element::locale();
            let group = current == DesktopTab::Team && nav.group.get().is_some();
            untracked(move || match current {
                DesktopTab::Chat => view()
                    .flex_1()
                    .child(toolbar(nav))
                    .child(super::actions::onboarding(store))
                    .child(chief_reports(nav))
                    .child(chat::chat_view(store))
                    .into_element(),
                DesktopTab::Remote => remote::remote_panel(store).into_element(),
                DesktopTab::Team if group => groups::screen(nav).into_element(),
                DesktopTab::Team => overview(nav).into_element(),
                other => workbench::workbench_view(store, other).into_element(),
            })
        })
    };
    view()
        .flex_1()
        .bg(move || theme().background)
        .child(when(move||store.read(|s|!s.tray_ready && s.last_notice.is_some()),move||{
            view().test_id("host-startup-error").p_4().gap_3()
              .child(section_heading(crate::ui::locale::l("Personal Host unavailable"),1))
              .child(body_text(move||store.read(|s|s.last_notice.clone().unwrap_or_default())))
              .child(caption_text(crate::ui::locale::l("Quit and reopen the original installation. If your system key store is locked, unlock it first. Keep the existing profile and pairing data.")))
              .child(keychain_recovery(store))
              .child(action_button("host-exit",crate::ui::locale::l("Quit Boki"),ButtonVariant::Outline,ButtonSize::Sm,None,false,move||{store.request_quit();}))
        }))
        .child(when(move||store.read(|s|s.tray_ready||s.last_notice.is_none()),move||
            resizable_panel_group()
                .test_id("desktop-panes")
                .direction(ResizableDirection::Horizontal)
                .handle_accessibility_label(crate::ui::locale::l("Resize columns"))
                .app_class("flex-1 min-h-0")
                .child(
                    resizable_panel()
                        .test_id("sidebar")
                        .size(px(240.))
                        .min_size(px(200.))
                        .max_size(px(400.))
                        .visible(nav.sidebar)
                        .child(
                            view()
                                .flex_1()
                                .bg(move || theme().sidebar)
                                .child(dynamic(move || {
                                    if settings.get() {
                                        scroll().flex_1().child(settings_rail(nav)).into_element()
                                    } else {
                                        bots(nav, quick).into_element()
                                    }
                                }))
                                .child(footer(nav)),
                        ),
                )
                .child(
                    resizable_panel()
                        .test_id("main-pane")
                        .min_size(px(400.))
                        .child(pane()),
                )
                .child(
                    resizable_panel()
                        .test_id("inspector")
                        .size(px(360.))
                        .min_size(px(320.))
                        .max_size(px(960.))
                        .visible(move || (nav.inspect.get() || nav.browser.get() || nav.reports.visible()) && !settings.get())
                        .child(dynamic(move|| if nav.reports.visible(){super::reports::panel(nav).into_element()}else if nav.browser.get() && tab.get()==DesktopTab::Chat {super::browser::pane(nav).into_element()}else{inspector(nav).into_element()})),
                ),
        ))
        .child(super::quick_switcher_dialog(nav,quick))
        .child(dynamic(move || match nav.editor.get() {
            Some(editor) => untracked(move || editor_dialog(nav, editor).into_element()),
            None => view().into_element(),
        }))
}

fn keychain_recovery(_store: BokiStore) -> AnyElement {
    #[cfg(target_os = "macos")]
    if let Some(r) = use_context::<crate::keychain::Recovery>() {
        return when(move||r.available.get(), move||{
            view().gap_2().child(body_text(crate::ui::locale::l("After a signing change, macOS may ask about existing Boki items. Review the app identity in each prompt. Background startup requires lasting access. Cancel to keep your profile unchanged.")))
            .child(action_button("keychain-recover",crate::ui::locale::l("Request Keychain access"),ButtonVariant::Outline,ButtonSize::Sm,None,false,move||r.retry(_store)))
        }).into_element();
    }
    view().into_element()
}

fn settings_rail(nav: Nav) -> impl IntoElement {
    use super::settings::tr;
    let query = signal(SharedString::default());
    let store = nav.store;
    view()
        .p_3()
        .gap_2()
        .child(action_button(
            "nav-tab-chat",
            ||tr("nav.back"),
            ButtonVariant::Ghost,
            ButtonSize::Sm,
            Some("chevron-left"),
            false,
            move || store.set_desktop_tab(DesktopTab::Chat),
        ))
        .child(section_heading(||tr("nav.settings"), 2))
        .child(nsh_design::input().test_id("settings-search").placeholder(||tr("nav.search")).value(move||Some(query.get())).on_change(move|v:&SharedString|query.set(v.clone())))
        .child(dynamic(move||{
            let filter=query.get().to_lowercase();
            let mut found=DesktopTab::ALL
                .into_iter()
                .filter(|t| !matches!(t, DesktopTab::Team | DesktopTab::Chat))
                .filter_map(|tab|{
                    let title=tr(&format!("nav.{}",tab.id()));
                    let keywords=match tab{
                        DesktopTab::General=>"theme language appearance launch startup login notification price dreaming next prompt 中文 语言 主题 登录",
                        DesktopTab::Abilities=>"permissions tool mode observe rules 权限",DesktopTab::Connections=>"apps account notion dingtalk feishu google drive outlook microsoft onedrive 连接 文档 文件 钉钉 飞书",DesktopTab::Channels=>"wechat wecom dingtalk feishu lark 微信 飞书 钉钉 企微",
                        DesktopTab::Device=>"diagnostics rules platform 诊断 权限",
                        DesktopTab::Providers=>"models API key 模型",
                        DesktopTab::Remote=>"phone pairing QR relay 配对 手机",
                        DesktopTab::Automation=>"schedule daily dreaming 记忆",
                        _=>""
                    };
                    let index=format!("{} {} {keywords}",title,tab.label()).to_lowercase();
                    filter.split_whitespace().all(|term|index.contains(term)).then_some((tab,title))
                }).collect::<Vec<_>>();
            found.sort_by_key(|(_,title)|!title.to_lowercase().starts_with(filter.trim()));
            if found.is_empty(){return caption_text(crate::ui::locale::l("No matching settings")).into_element()}
            view().gap_2().children(found.into_iter().map(move |(tab,title)| {
                    let active = computed(move || store.read(|s| s.desktop_tab == tab));
                    nsh_base::button()
                        .test_id(tab_test_id(tab))
                        .selected(active)
                        .accessibility_label(title.clone())
                        .app_class(move || {
                            Some(SharedString::from(item_box(
                                ItemVariant::Default,
                                ItemSize::Sm,
                                true,
                                active.get(),
                                false,
                            )))
                        })
                        .on_press(move || store.set_desktop_tab(tab))
                        .child(icon().name(tab.icon()).size(16.))
                        .child(body_text(title))
                })).into_element()
        }))
}

fn footer(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    view()
        .p_2()
        .gap_1()
        .child(divider(nsh_design::SeparatorOrientation::Horizontal))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(icon_action(
                    "open-settings",
                    "settings",
                    crate::ui::locale::l("Settings"),
                    false,
                    move || store.set_desktop_tab(DesktopTab::General),
                ))
                .child(view().flex_1().child(caption_text(move || {
                    store.read(|s| {
                        SharedString::from(crate::ui::locale::local_format!(
                            "Remote listeners · {}",
                            "远程监听 · {}",
                            "遠程監聽 · {}",
                            s.host_port_count
                        ))
                    })
                })))
                .child(icon_action(
                    "desktop-quit",
                    "power",
                    crate::ui::locale::l("Quit Boki"),
                    false,
                    move || {
                        store.request_quit();
                    },
                )),
        )
}

fn bots(nav: Nav, quick: Signal<bool>) -> impl IntoElement {
    let query = signal(SharedString::default());
    let store = nav.store;
    let selected = computed(move || nav.active().map(|a| a.id));
    let rows = computed(move || {
        let q = query.get().to_lowercase();
        nav.board.with(|b| {
            b.agents
                .iter()
                .filter(|a| a.standing != Standing::Archived && a.name.to_lowercase().contains(&q))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let all = computed(move || {
        store.read(|s| s.desktop_tab == DesktopTab::Team) && nav.group.get().is_none()
    });
    view()
        .test_id("desktop-sidebar")
        .flex_1()
        .min_h(px(0.))
        .child(
            view()
                .h(px(52.))
                .px_3()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    view()
                        .flex_1()
                        .child(text("Boki").text_sm().font_weight(FontWeight::SEMIBOLD)),
                )
                .child(icon_action(
                    "desktop-quick-switch-btn",
                    "command",
                    crate::ui::locale::l("Quick switch"),
                    false,
                    move || quick.set(true),
                ))
                .child(icon_action(
                    "bot-new",
                    "plus",
                    crate::ui::locale::l("New bot"),
                    move || nav.busy(),
                    move || nav.editor.set(Some(Editor::Bot(None))),
                )),
        )
        .child(
            view().px_3().pb_2().child(
                input_group()
                    .app_class("h-8 flex-row items-center")
                    .child(
                        input_group_addon()
                            .align(InputGroupAddonAlign::InlineStart)
                            .child(icon().name("search").size(15.)),
                    )
                    .child(
                        input_group_input()
                            .test_id("bot-search")
                            .placeholder(crate::ui::locale::l("Search bots"))
                            .accessibility_label(crate::ui::locale::l("Search bots"))
                            .value(move || Some(query.get()))
                            .on_change(move |v: &SharedString| query.set(v.clone())),
                    ),
            ),
        )
        .child(
            view().px_2().child(
                nsh_base::button()
                    .test_id("shell-all")
                    .accessibility_label(crate::ui::locale::l("All bots"))
                    .selected(all)
                    .app_class(move || {
                        Some(SharedString::from(item_box(
                            ItemVariant::Default,
                            ItemSize::Sm,
                            true,
                            all.get(),
                            false,
                        )))
                    })
                    .on_press(move || nav.open_group(None, None))
                    .child(icon().name("layout-dashboard").size(16.))
                    .child(body_text(crate::ui::locale::l("All bots")))
                    .child(caption_text(move || {
                        nav.board.with(|b| {
                            if b.inbox.is_empty() {
                                SharedString::default()
                            } else {
                                crate::ui::locale::local_format!(
                                    "{} new",
                                    "{} 条新消息",
                                    "{} 條新訊息",
                                    b.inbox.len()
                                )
                                .into()
                            }
                        })
                    })),
            ),
        )
        .child(
            view()
                .px_4()
                .pt_2()
                .pb_1()
                .child(caption_text(crate::ui::locale::l("Bots"))),
        )
        .child(
            list(
                move || rows.with(Vec::len),
                move |at| {
                    let row = computed(move || rows.with(|v| v.get(at.index()).cloned()));
                    let active = computed(move || {
                        store.read(|s| s.desktop_tab == DesktopTab::Chat)
                            && row.with(|v| {
                                v.as_ref()
                                    .is_some_and(|a| selected.get().as_ref() == Some(&a.id))
                            })
                    });
                    let name = computed(move || {
                        row.with(|v| {
                            SharedString::from(
                                v.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
                            )
                        })
                    });
                    view().px_2().child(
                        nsh_base::button()
                            .test_id("conv-bot")
                            .w_full()
                            .selected(active)
                            .accessibility_label(move || Some(name.get()))
                            .app_class(move || {
                                Some(SharedString::from(item_box(
                                    ItemVariant::Default,
                                    ItemSize::Sm,
                                    true,
                                    active.get(),
                                    false,
                                )))
                            })
                            .on_press(move || {
                                if let Some(a) = row.get_untracked() {
                                    nav.start(&a.main)
                                }
                            })
                            .child(avatar().name(name).size(AvatarSize::Md))
                            .child(
                                view()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .gap_0p5()
                                    .child(
                                        text(name)
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .app_class("line-clamp-1"),
                                    )
                                    .child(
                                        text(move || {
                                            row.with(|a| {
                                                let Some(a) = a else {
                                                    return SharedString::default();
                                                };
                                                if a.standing == Standing::Suspended {
                                                    return crate::ui::locale::l("Paused").into();
                                                }
                                                store.read(|s| {
                                                    s.threads
                                                        .iter()
                                                        .find(|t| t.id.as_ref() == a.main)
                                                        .map(|t| t.subtitle.clone())
                                                        .unwrap_or_default()
                                                })
                                            })
                                        })
                                        .text_xs()
                                        .app_class("line-clamp-1")
                                        .text_color(move || theme().muted_foreground),
                                    ),
                            )
                            .child(caption_text(move || {
                                row.with(|a| {
                                    nav.board.with(|b| {
                                        let n = b
                                            .inbox
                                            .iter()
                                            .filter(|i| {
                                                a.as_ref().is_some_and(|a| i.bot.as_str() == a.id)
                                            })
                                            .count();
                                        if n == 0 {
                                            SharedString::default()
                                        } else {
                                            format!("! {n}").into()
                                        }
                                    })
                                })
                            })),
                    )
                },
            )
            .key_at(move |i| rows.with(|v| v[i].id.clone()))
            .test_id("bot-list")
            .estimated_item_size(px(56.))
            .flex_1()
            .empty(caption_text(crate::ui::locale::l("No matching bots"))),
        )
        .child(groups::rail(nav))
}

pub(super) fn chief_menu(nav: Nav, group: Option<String>) -> impl IntoElement {
    dynamic(move || {
        let b = nav.board.get();
        let scope = group
            .clone()
            .map_or(BoardScope::Global, |group_id| BoardScope::Group {
                group_id,
            });
        let assigned = b
            .chiefs
            .iter()
            .find(|c| c.scope == scope)
            .and_then(|c| c.bot_id.as_ref());
        let name = assigned
            .and_then(|id| b.agents.iter().find(|a| a.id == id.as_str()))
            .map_or(crate::ui::locale::l("Off"), |a| &a.name);
        let off = group.clone();
        let mut menu = dropdown_menu()
            .trigger(
                button()
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .test_id("chief-menu")
                    .child(crate::ui::locale::local_format!(
                        "Chief · {name}",
                        "总助手 · {name}",
                        "總助手 · {name}"
                    ))
                    .child(icon().name("chevron-down").size(14.)),
            )
            .child(
                dropdown_menu_item()
                    .label(crate::ui::locale::l("Off"))
                    .on_select(move |_: &()| {
                        nav.store.board_action(Act::Chief {
                            group: off.clone(),
                            bot: None,
                        })
                    }),
            );
        for a in b
            .agents
            .into_iter()
            .filter(|a| a.standing == Standing::Active)
        {
            let g = group.clone();
            menu = menu.child(dropdown_menu_item().label(a.name).on_select(move |_: &()| {
                nav.store.board_action(Act::Chief {
                    group: g.clone(),
                    bot: Some(a.id.clone()),
                })
            }));
        }
        menu
    })
}

pub(super) fn toggle(nav: Nav) -> impl IntoElement {
    icon_action(
        "sidebar-toggle",
        "panel-left",
        crate::ui::locale::l("Toggle sidebar"),
        false,
        move || nav.sidebar.set(!nav.sidebar.get_untracked()),
    )
}
pub(super) fn show_inspector(nav: Nav) -> impl IntoElement {
    icon_action(
        "inspector-toggle",
        "panel-right",
        crate::ui::locale::l("Toggle inspector"),
        false,
        move || nav.inspect.set(!nav.inspect.get_untracked()),
    )
}
// A slow or interrupted Chief turn must not hide a report already published by the Lead.
fn chief_reports(nav: Nav) -> impl IntoElement {
    let active = computed(move || nav.store.read(|s| s.active_thread_id.clone()));
    dynamic(move || {
        let board = nav.board.get();
        let main = active.get();
        let Some(bot) = board.agents.iter().find(|a| a.main == main.as_ref()) else {
            return view().into_element();
        };
        let reports = board
            .topics
            .iter()
            .filter(|topic| {
                !topic.archived
                    && board.chiefs.iter().any(|assignment| {
                        assignment
                            .bot_id
                            .as_ref()
                            .is_some_and(|id| id.as_str() == bot.id)
                            && match &assignment.scope {
                                BoardScope::Global => true,
                                BoardScope::Group { group_id } => group_id == &topic.group_id,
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
                            && p.kind == crate::board::TopicPostKind::Synthesis
                    })
                    .max_by_key(|p| p.seq)
                    .map(|p| (topic, p))
            });
        let Some((topic, post)) = reports.max_by_key(|(_, p)| p.at) else {
            return view().into_element();
        };
        let group = topic.group_id.clone();
        let id = topic.id.clone();
        let author = board
            .agents
            .iter()
            .find(|a| a.id == post.author)
            .map_or(post.author.as_str(), |a| a.name.as_str());
        view()
            .px_4()
            .py_2()
            .gap_1()
            .test_id("chief-latest-report")
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(caption_text(crate::ui::locale::local_format!(
                        "BBS · Latest delivery from {author}",
                        "BBS · {author} 的最新交付",
                        "BBS · {author} 的最新交付"
                    )))
                    .child(action_button(
                        "chief-report-source",
                        crate::ui::locale::l("View topic"),
                        ButtonVariant::Ghost,
                        ButtonSize::Sm,
                        Some("arrow-right"),
                        false,
                        move || nav.open_group(Some(group.clone()), Some(id.clone())),
                    )),
            )
            .child(text(post.text.clone()).number_of_lines(2))
            .into_element()
    })
}

fn toolbar(nav: Nav) -> impl IntoElement {
    view()
        .test_id("conv-header")
        .h(px(52.))
        .px_3()
        .gap_2()
        .items_center()
        .flex_row()
        .child(toggle(nav))
        .child(
            view()
                .flex_1()
                .flex_row()
                .gap_2()
                .items_center()
                .child(
                    text(move || {
                        SharedString::from(nav.active().map(|a| a.name).unwrap_or_default())
                    })
                    .font_weight(FontWeight::MEDIUM)
                    .text_sm(),
                )
                .child(status_chip(
                    "current-thread-kind",
                    move || {
                        nav.store.read(|s| {
                            s.threads
                                .iter()
                                .find(|t| t.id == s.active_thread_id)
                                .map(|t| {
                                    if t.kind == crate::store::ThreadKind::Main {
                                        SharedString::from(crate::ui::locale::l("Main"))
                                    } else {
                                        t.title.clone()
                                    }
                                })
                                .unwrap_or_default()
                        })
                    },
                    nsh_design::BadgeVariant::Secondary,
                )),
        )
        .child(super::actions::conversation(nav))
        .child(super::reports::entry(nav))
        .child(icon_action(
            "browser-open",
            "globe",
            crate::ui::locale::l("Browser"),
            false,
            move || {
                nav.reports.hide();
                nav.browser.set(!nav.browser.get_untracked())
            },
        ))
        .child(icon_action(
            "thread-new-start",
            "square-pen",
            crate::ui::locale::l("New thread"),
            move || nav.busy(),
            move || {
                if let Some(a) = nav.active() {
                    nav.editor.set(Some(Editor::Thread(a.id)))
                }
            },
        ))
        .child(dynamic(move || match nav.active() {
            None => view().into_element(),
            Some(a) => {
                let edit = a.clone();
                let pause = a.clone();
                let paused = a.standing == Standing::Suspended;
                dropdown_menu()
                    .trigger(
                        button()
                            .size(ButtonSize::IconSm)
                            .variant(ButtonVariant::Ghost)
                            .accessibility_label(crate::ui::locale::l("Bot settings"))
                            .test_id("bot-settings")
                            .child(icon().name("ellipsis").size(16.)),
                    )
                    .child(
                        dropdown_menu_item()
                            .label(crate::ui::locale::l("Edit bot"))
                            .on_select(move |_: &()| {
                                nav.editor.set(Some(Editor::Bot(Some(edit.clone()))))
                            }),
                    )
                    .child(
                        dropdown_menu_item()
                            .label(if paused {
                                crate::ui::locale::l("Resume")
                            } else {
                                crate::ui::locale::l("Pause")
                            })
                            .on_select(move |_: &()| {
                                nav.store.board_action(Act::Standing {
                                    id: pause.id.clone(),
                                    standing: if paused {
                                        Standing::Active
                                    } else {
                                        Standing::Suspended
                                    },
                                })
                            }),
                    )
                    .child(
                        dropdown_menu_item()
                            .label(crate::ui::locale::l("Archive bot…"))
                            .on_select(move |_: &()| {
                                nav.editor.set(Some(Editor::Archive(a.clone())))
                            }),
                    )
                    .into_element()
            }
        }))
        .child(show_inspector(nav))
}
fn overview(nav: Nav) -> impl IntoElement {
    view()
        .flex_1()
        .child(
            view()
                .h(px(52.))
                .flex_row()
                .items_center()
                .px_3()
                .gap_2()
                .child(toggle(nav))
                .child(
                    view()
                        .flex_1()
                        .child(section_heading(crate::ui::locale::l("All bots"), 2)),
                )
                .child(chief_menu(nav, None))
                .child(show_inspector(nav)),
        )
        .child(
            scroll().max_h(px(310.)).child(
                view()
                    .p_4()
                    .gap_3()
                    .child(inbox::inbox(nav.store))
                    .child(super::actions::upcoming(nav)),
            ),
        )
        .child(
            view()
                .px_4()
                .pb_2()
                .child(section_heading(crate::ui::locale::l("Threads"), 2)),
        )
        .child(thread_rows(nav, false))
}

fn thread_rows(nav: Nav, filter: bool) -> impl IntoElement {
    let rows = computed(move || {
        let selected = filter.then(|| nav.active()).flatten();
        nav.store.read(|s| {
            s.threads
                .iter()
                .filter(|t| {
                    selected
                        .as_ref()
                        .is_none_or(|a| s.board.thread_bots.get(t.id.as_ref()) == Some(&a.id))
                })
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    list(
        move || rows.with(Vec::len),
        move |at| {
            let row = computed(move || rows.with(|v| v.get(at.index()).cloned()));
            let selected = computed(move || {
                row.with(|v| {
                    v.as_ref()
                        .is_some_and(|t| nav.store.read(|s| s.active_thread_id == t.id))
                })
            });
            view().px_2().child(
                nsh_base::button()
                    .selected(selected)
                    .app_class(move || {
                        Some(SharedString::from(item_box(
                            ItemVariant::Default,
                            ItemSize::Sm,
                            true,
                            selected.get(),
                            false,
                        )))
                    })
                    .on_press(move || {
                        if let Some(t) = row.get_untracked() {
                            nav.start(&t.id)
                        }
                    })
                    .child(icon().name("message-square").size(16.))
                    .child(
                        view()
                            .flex_1()
                            .gap_1()
                            .min_w(px(0.))
                            .child(
                                text(move || {
                                    row.with(|r| {
                                        r.as_ref().map(|t| t.title.clone()).unwrap_or_default()
                                    })
                                })
                                .text_sm()
                                .app_class("line-clamp-1"),
                            )
                            .child(caption_text(move || {
                                row.with(|r| {
                                    SharedString::from(r.as_ref().map_or("", |t| t.status.label()))
                                })
                            })),
                    ),
            )
        },
    )
    .key_at(move |i| rows.with(|v| v[i].id.clone()))
    .estimated_item_size(px(60.))
    .test_id("thread-list")
    .flex_1()
}
fn inspector(nav: Nav) -> impl IntoElement {
    view()
        .flex_1()
        .child(
            view()
                .h(px(52.))
                .px_3()
                .flex_row()
                .items_center()
                .justify_between()
                .child(section_heading(crate::ui::locale::l("Threads"), 2))
                .child(icon_action(
                    "inspector-close",
                    "x",
                    crate::ui::locale::l("Close inspector"),
                    false,
                    move || nav.inspect.set(false),
                )),
        )
        .child(dynamic(move || {
            if !nav.inspect.get() {
                return view().into_element();
            }
            if nav.topic.get().is_some() && nav.store.read(|s| s.desktop_tab == DesktopTab::Team) {
                return view()
                    .flex_1()
                    .child(chat::chat_view(nav.store))
                    .into_element();
            }
            untracked(move || thread_rows(nav, true).into_element())
        }))
}

fn editor_dialog(nav: Nav, editor: Editor) -> impl IntoElement {
    let (title, initial, detail, action) = match &editor {
        Editor::Bot(a) => (
            if a.is_some() {
                crate::ui::locale::l("Edit bot")
            } else {
                crate::ui::locale::l("New bot")
            },
            a.as_ref().map(|v| v.name.clone()),
            a.as_ref().map(|v| v.instructions.clone()),
            crate::ui::locale::l("Save bot"),
        ),
        Editor::Group(g) => (
            if g.is_some() {
                crate::ui::locale::l("Edit group")
            } else {
                crate::ui::locale::l("New group")
            },
            g.as_ref().map(|v| v.name.clone()),
            g.as_ref().map(|v| v.announcement.clone()),
            crate::ui::locale::l("Save group"),
        ),
        Editor::Thread(_) => (
            crate::ui::locale::l("New thread"),
            None,
            None,
            crate::ui::locale::l("Create thread"),
        ),
        Editor::Archive(_) => (
            crate::ui::locale::l("Archive bot?"),
            None,
            None,
            crate::ui::locale::l("Archive permanently"),
        ),
        Editor::Budget(t) => (
            crate::ui::locale::l("Topic budget"),
            t.budget.map(|n| n.to_string()),
            None,
            crate::ui::locale::l("Save budget"),
        ),
    };
    let value = signal(SharedString::from(initial.unwrap_or_default()));
    let info = signal(SharedString::from(detail.unwrap_or_default()));
    let destructive = matches!(editor, Editor::Archive(_));
    let mut body = view().gap_3();
    let (field_id, label, hint, button_id) = match &editor {
        Editor::Bot(_) => (
            "bot-name",
            crate::ui::locale::l("Name"),
            crate::ui::locale::l("Display name"),
            "bot-save",
        ),
        Editor::Group(_) => (
            "group-dialog-name",
            crate::ui::locale::l("Name"),
            crate::ui::locale::l("Group name"),
            "group-dialog-save",
        ),
        Editor::Thread(_) => (
            "thread-title",
            crate::ui::locale::l("Title"),
            crate::ui::locale::l("Thread title"),
            "thread-save",
        ),
        Editor::Archive(_) => (
            "archive",
            crate::ui::locale::l("Archive"),
            "",
            "archive-confirm",
        ),
        Editor::Budget(_) => (
            "topic-budget",
            crate::ui::locale::l("Tokens"),
            crate::ui::locale::l("Leave blank for unlimited"),
            "budget-save",
        ),
    };
    if let Editor::Archive(a) = &editor {
        body = body.child(body_text(crate::ui::locale::local_format!(
            "Archive {} and stop its work? Its posts stay on the board. This cannot be undone.",
            "归档 {} 并停止其工作？已发布的帖子会保留，此操作无法撤销。",
            "歸檔 {} 並停止其工作？已發佈的帖子會保留，此操作無法撤銷。",
            a.name
        )));
    } else {
        body = body.child(field_group_input(
            field_id,
            label,
            hint,
            None,
            true,
            move || Some(value.get()),
            false,
            move |v: &SharedString| value.set(v.clone()),
        ));
    }
    if matches!(editor, Editor::Bot(_) | Editor::Group(_)) {
        let (key, title, hint) = if matches!(editor, Editor::Bot(_)) {
            (
                "bot-instructions",
                crate::ui::locale::l("Instructions"),
                crate::ui::locale::l("Describe this bot’s role and how it should work"),
            )
        } else {
            (
                "group-dialog-announcement",
                crate::ui::locale::l("Announcement"),
                crate::ui::locale::l("What should every bot called here know?"),
            )
        };
        body = body.child(field_group_textarea(
            key,
            title,
            hint,
            move || Some(info.get()),
            false,
            move |s: &SharedString| info.set(s.clone()),
        ));
    }
    let blank_ok = destructive || matches!(editor, Editor::Budget(_));
    let identity = new_id("id");
    dialog()
        .dialog_test_id(if matches!(editor, Editor::Group(_)) {
            "group-dialog"
        } else {
            "bot-dialog"
        })
        .open(true)
        .on_open_change(move |next: &bool| {
            if !*next && !nav.busy() {
                nav.editor.set(None)
            }
        })
        .child(dialog_header().child(dialog_title().child(title)))
        .child(dialog_body().child(body))
        .child(
            dialog_footer().child(
                view()
                    .flex_row()
                    .gap_2()
                    .justify_end()
                    .child(action_button(
                        "editor-cancel",
                        crate::ui::locale::l("Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Sm,
                        None,
                        move || nav.busy(),
                        move || nav.editor.set(None),
                    ))
                    .child(action_button(
                        button_id,
                        action,
                        if destructive {
                            ButtonVariant::Destructive
                        } else {
                            ButtonVariant::Default
                        },
                        ButtonSize::Sm,
                        None,
                        move || nav.busy() || (!blank_ok && value.with(|v| v.trim().is_empty())),
                        move || {
                            let id = match &identity {
                                Ok(id) => id.clone(),
                                Err(e) => {
                                    toast_error(*e);
                                    return;
                                }
                            };
                            let name = value.get_untracked().trim().to_owned();
                            let details = info.get_untracked().to_string();
                            let cmd = match &editor {
                                Editor::Bot(a) => Act::Bot {
                                    id: a.as_ref().map_or(id, |a| a.id.clone()),
                                    name,
                                    instructions: details,
                                    edit: a.is_some(),
                                },
                                Editor::Group(g) => Act::Group {
                                    id: g.as_ref().map_or(id, |g| g.id.clone()),
                                    name,
                                    announcement: details,
                                },
                                Editor::Thread(bot) => Act::OpenThread {
                                    bot: bot.clone(),
                                    request: id,
                                    title: name,
                                },
                                Editor::Archive(a) => Act::Standing {
                                    id: a.id.clone(),
                                    standing: Standing::Archived,
                                },
                                Editor::Budget(t) => {
                                    let budget = if name.is_empty() {
                                        None
                                    } else if let Ok(n) = name.parse() {
                                        Some(n)
                                    } else {
                                        toast_error(crate::ui::locale::l(
                                            "Enter a whole number of tokens.",
                                        ));
                                        return;
                                    };
                                    Act::Options {
                                        topic: t.id.clone(),
                                        archived: t.archived,
                                        pinned: t.pinned,
                                        budget,
                                    }
                                }
                            };
                            nav.store.board_action(cmd)
                        },
                    )),
            ),
        )
}
