//! The desktop window: bots and channels in the sidebar, or settings in the same place; one page
//! beside it; and, when asked for, reports, a browser or more chats at the right.
#![cfg(not(any(target_os = "ios", target_os = "android")))]

mod abilities;
mod apps;
mod automation;
mod bots;
pub(crate) mod browser;
mod channels;
mod chat;
#[cfg(target_os = "macos")]
mod code;
mod general;
mod home;
mod messaging;
mod messenger;
mod models;
mod nav;
pub mod notices;
mod phones;
mod profile;
mod quota;
mod reports;
mod settings;
#[cfg(target_os = "macos")]
mod tasks;
#[cfg(target_os = "macos")]
mod terminals;
mod tools;
pub(crate) mod voice;

use nsh_core::element::linked_signal;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_design::{
    ButtonVariant, CommandItem, ResizableDirection, command_dialog, resizable_panel,
    resizable_panel_group, sidebar, sidebar_content, sidebar_footer, sidebar_group,
    sidebar_group_label, sidebar_header, sidebar_menu, spinner, toast_error,
};

use crate::board::Agent;
use crate::conversation::thread_name;
use crate::store::{
    BokiState, BokiStore, DesktopTab, RelayUiState, StartHelp, ThreadKind, ThreadSummary,
    boki_store,
};
use crate::ui::{
    btn, face, heading, host_status, icon_btn, inset, label, line_row, nav_item, nav_row, say,
    search_row, thread_line, title_strip, tr, ui_font_class, unread_dot,
};
use nav::{Beside, Editor, Nav};

/// Desktop layout (`>= 768pt`).
pub fn desktop_shell() -> impl IntoElement {
    let store = boki_store();
    general::init();
    let save_dialog = apps::save_dialog(store);
    let tab = computed(move || store.read(|s| s.desktop_tab));
    let nav = Nav {
        store,
        board: computed(move || store.read(|s| s.board.clone())),
        reports: reports::Desk::install(store),
        channel: signal(None),
        topic: signal(None),
        inspect: signal(store.read_untracked(|s| s.side_thread_id.is_some())),
        browser: linked_signal(move || {
            let _ = tab.get();
            false
        }),
        profile: linked_signal(move || {
            let _ = tab.get();
            None
        }),
        sidebar: signal(true),
        searching: signal(false),
        editor: signal(None),
        leaving: signal(None),
        draft: signal(SharedString::default()),
        post_id: signal(None),
        tag: signal(None),
        archived: signal(false),
        #[cfg(target_os = "macos")]
        code: use_context(),
        #[cfg(target_os = "macos")]
        tasks: tasks::Desk::install(store),
    };
    #[cfg(target_os = "macos")]
    if let Some(code) = nav.code {
        effect(move || {
            if code.selected().is_some() {
                nav.tasks.open.set(false);
            }
        });
        effect(move || {
            let tab = tab.get();
            untracked(|| code.visit(tab));
        });
        // NSH takes every Command+C for a copy, which a text field or a terminal would keep.
        let anywhere = KeyOptions {
            when: nsh_core::keymap::When::Always,
            ..KeyOptions::default()
        };
        on_key_with("mod+shift+c", anywhere, move |_| {
            code.switch(store, tab.get_untracked() != DesktopTab::Code);
        });
    }
    crate::ui::nav::install_portraits(nav.board);
    follow_receipts(nav);
    notices::follow(nav);

    let stopped = computed(move || store.read(|s| s.host_stopped.is_some()));
    on_key("mod+k", move |_| {
        if !stopped.get_untracked() {
            nav.searching.set(!nav.searching.get_untracked());
        }
    });
    // A bound Escape never reaches a dialog, so it is bound only while search is open.
    effect(move || {
        if nav.searching.get() {
            on_key("escape", move |_| nav.searching.set(false));
        }
    });
    on_key("mod+,", move |_| store.set_desktop_tab(DesktopTab::General));
    on_key("mod+n", move |_| {
        if !stopped.get_untracked() {
            nav.editor.set(Some(Editor::Bot));
        }
    });
    on_key("mod+b", move |_| {
        if !nav.reports.editing() {
            nav.toggle_sidebar();
        }
    });

    view()
        .test_id("desktop-shell")
        .app_class(ui_font_class)
        .flex_1()
        .child(dynamic(move || {
            if stopped.get() {
                untracked(|| {
                    view()
                        .flex_1()
                        .child(title_strip())
                        .child(stopped_page(store))
                        .into_element()
                })
            } else {
                untracked(|| panes(nav, tab).into_element())
            }
        }))
        .child(search_dialog(nav))
        .child(bots::editor(nav))
        .child(save_dialog)
}

/// What the board answers: a refusal in its words, or the thing just made, opened.
fn follow_receipts(nav: Nav) {
    let store = nav.store;
    let receipt = computed(move || store.read(|s| s.board_reply.clone()));
    effect(move || {
        let Some(result) = receipt.get() else { return };
        untracked(move || {
            nav.reports
                .receipt(result.as_ref().ok().map(|v| v.as_str()));
            store.update(|s| s.board_reply = None);
            let id = match result {
                Ok(id) => id,
                Err(err) => {
                    nav.leaving.set(None);
                    toast_error(say(&err));
                    return;
                }
            };
            let main = nav
                .board
                .with(|b| b.agents.iter().find(|a| a.id == id).map(|a| a.main.clone()));
            match nav.editor.get_untracked() {
                Some(Editor::Bot) => {
                    if let Some(main) = main {
                        nav.open_chat(&main);
                    }
                }
                Some(Editor::Thread(_)) => nav.open_chat(&id),
                Some(Editor::Channel(_)) => nav.open_channel(Some(id), None),
                Some(Editor::Limit(_)) => {}
                None if nav.leaving.get_untracked().as_ref() == Some(&id) => nav.open_home(),
                None if nav.post_id.get_untracked().is_some()
                    && nav.board.with(|b| b.topics.iter().any(|t| t.id == id)) =>
                {
                    nav.open_channel(nav.channel.get_untracked(), Some(id));
                }
                None => {}
            }
            nav.leaving.set(None);
            nav.editor.set(None);
        });
    });
}

fn panes(nav: Nav, tab: Memo<DesktopTab>) -> impl IntoElement {
    let in_settings = computed(move || tab.get().in_settings());
    resizable_panel_group()
        .test_id("desktop-panes")
        .direction(ResizableDirection::Horizontal)
        .handle_accessibility_label(move || Some(tr("nav.resize")))
        .quiet(true)
        .app_class("min-h-0 flex-1")
        .child(
            resizable_panel()
                .test_id("sidebar")
                .size(px(256.0))
                .min_size(px(208.0))
                .max_size(px(400.0))
                .fixed(true)
                .visible(computed(move || nav.sidebar_shown()))
                .child(
                    view().test_id("desktop-sidebar").flex_1().child(
                        sidebar()
                            .app_class("border-r-0")
                            .child(sidebar_top())
                            .child(dynamic(move || {
                                if in_settings.get() {
                                    untracked(|| settings_sidebar(nav).into_element())
                                } else {
                                    untracked(|| main_sidebar(nav).into_element())
                                }
                            })),
                    ),
                ),
        )
        .child(
            resizable_panel()
                .test_id("main-pane")
                .min_size(px(400.0))
                .child(main_pane(nav, tab)),
        )
        .child(
            resizable_panel()
                .test_id("inspector")
                .size(px(380.0))
                .min_size(px(320.0))
                .max_size(px(960.0))
                .fixed(true)
                .visible(computed(move || nav.panel_shown()))
                .child(side_pane(nav)),
        )
}

/// The sidebar's top: room for the traffic lights where the system draws them.
fn sidebar_top() -> impl IntoElement {
    view().children(matches!(try_os(), Some(Os::MacOs)).then(title_strip))
}

fn main_pane(nav: Nav, tab: Memo<DesktopTab>) -> impl IntoElement {
    let store = nav.store;
    let in_channel = computed(move || nav.channel.with(Option::is_some));
    view()
        .app_class("min-w-0 flex-1 bg-background")
        .child(dynamic(move || {
            let tab = tab.get();
            let in_channel = tab == DesktopTab::Team && in_channel.get();
            untracked(move || match tab {
                DesktopTab::Chat => chat::main_chat(nav).into_element(),
                DesktopTab::Team if in_channel => channels::channel_view(nav).into_element(),
                DesktopTab::Team => home::home_page(nav).into_element(),
                DesktopTab::General => general::general_page(store).into_element(),
                DesktopTab::Connections => apps::apps_page(store).into_element(),
                DesktopTab::Messaging => messaging::messaging_page(store).into_element(),
                DesktopTab::Abilities => abilities::abilities_page(store).into_element(),
                DesktopTab::Automation => automation::automation_page(nav).into_element(),
                DesktopTab::Remote => phones::phones_page(store).into_element(),
                #[cfg(target_os = "macos")]
                DesktopTab::Code => match nav.code {
                    Some(code) => code::code_page(nav, code).into_element(),
                    None => view().into_element(),
                },
                other => settings::settings_page(store, other).into_element(),
            })
        }))
}

fn side_pane(nav: Nav) -> impl IntoElement {
    let beside = computed(move || nav.beside());
    inset(dynamic(move || match beside.get() {
        Some(Beside::Reports) => untracked(|| reports::panel(nav).into_element()),
        Some(Beside::Browser) => untracked(|| browser::pane(nav).into_element()),
        Some(Beside::Profile) => untracked(|| profile::pane(nav).into_element()),
        Some(Beside::Chats) => untracked(|| bots::chats_pane(nav).into_element()),
        Some(Beside::Chat) => untracked(|| bots::side_chat(nav).into_element()),
        None => view().into_element(),
    }))
}

/// Boki does not run: why, and the ways on.
fn stopped_page(store: BokiStore) -> impl IntoElement {
    let stopped = computed(move || store.read(|s| s.host_stopped.clone()));
    let help = move || stopped.with(|s| s.as_ref().map(|s| s.help));
    let trying = move || stopped.with(|s| s.as_ref().is_some_and(|s| s.trying));
    let allow = move || help() == Some(StartHelp::AllowKeys);
    view()
        .test_id("host-startup-error")
        .app_class("w-full max-w-md flex-1 items-start justify-center gap-4 self-center px-6")
        .child(heading(move || {
            tr(if allow() {
                "stopped.needsYou"
            } else {
                "stopped.title"
            })
        }))
        .child(label(move || {
            stopped.with(|s| s.as_ref().map(|s| say(&s.why)).unwrap_or_default())
        }))
        .child(
            view()
                .app_class("flex-row items-center gap-2")
                .child(when(
                    move || help().is_some_and(|help| help != StartHelp::Quit),
                    move || {
                        crate::ui::primary_btn(
                            "host-start-again",
                            move || {
                                tr(if allow() {
                                    "stopped.allow"
                                } else {
                                    "action.retry"
                                })
                            },
                            trying,
                            move || store.start_again(),
                        )
                    },
                ))
                .child(btn(
                    "host-exit",
                    move || tr("tray.quit"),
                    ButtonVariant::Outline,
                    false,
                    move || {
                        store.request_quit();
                    },
                ))
                .child(when(trying, spinner)),
        )
}

/// Bots and channels, home over them, and what the computer is doing at the foot.
fn main_sidebar(nav: Nav) -> impl IntoElement {
    #[cfg(target_os = "macos")]
    if let Some(code) = nav.code {
        let in_code = computed(move || nav.store.read(|s| s.desktop_tab == DesktopTab::Code));
        return view()
            .flex_1()
            .child(code::mode_switch(nav, code))
            .child(dynamic(move || {
                if in_code.get() {
                    untracked(|| code::sidebar(nav, code).into_element())
                } else {
                    untracked(|| bot_sidebar(nav).into_element())
                }
            }))
            .child(sidebar_foot(
                nav.store,
                when(move || in_code.get(), move || quota::usage_foot(nav.store)),
            ));
    }
    view()
        .flex_1()
        .child(bot_sidebar(nav))
        .child(sidebar_foot(nav.store, view()))
}

fn bot_sidebar(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    let at_home = computed(move || {
        store.read(|s| s.desktop_tab == DesktopTab::Team) && nav.channel.with(Option::is_none)
    });
    let waiting = computed(move || nav.board.with(|b| Some(b.inbox.len())));
    let bots = computed(move || {
        nav.board
            .with(|b| nav::bots(b).cloned().collect::<Vec<_>>())
    });
    view()
        .flex_1()
        .child(
            sidebar_header().child(
                sidebar_menu()
                    .child(search_row("desktop-quick-switch-btn", move || {
                        nav.searching.set(true)
                    }))
                    .child(nav_item(
                        "shell-all",
                        "house",
                        move || tr("nav.home"),
                        at_home,
                        waiting,
                        move || nav.open_home(),
                    )),
            ),
        )
        .child(
            sidebar_content()
                .child(
                    sidebar_group()
                        .child(
                            sidebar_group_label()
                                .text(move || Some(tr("nav.bots")))
                                .child(icon_btn(
                                    "bot-new",
                                    "plus",
                                    "bots.new",
                                    move || nav.busy(),
                                    move || nav.editor.set(Some(Editor::Bot)),
                                )),
                        )
                        .child(view().test_id("bot-list").app_class("gap-0.5").child(each(
                            bots,
                            |bot: &Agent| bot.id.clone(),
                            move |bot, _| bots::bot_row(nav, computed(move || Some(bot.get()))),
                        ))),
                )
                .child(channels::channel_list(nav)),
        )
}

/// `above` is what only one of the sidebars has there.
fn sidebar_foot(store: BokiStore, above: impl IntoElement) -> impl IntoElement {
    let ready = computed(move || store.read(|s| s.tray_ready));
    sidebar_footer().child(above).child(
        view()
            .app_class("flex-row items-center gap-1 pl-2")
            .child(host_status("desktop-tray-badge", ready, move || {
                let (ready, reachable) = store.read(|s| {
                    (
                        s.tray_ready,
                        s.host_port_count > 0
                            || matches!(s.relay_state, RelayUiState::Connected { .. }),
                    )
                });
                tr(match (ready, reachable) {
                    (false, _) => "host.starting",
                    (true, true) => "host.phone",
                    (true, false) => "host.ready",
                })
            }))
            .child(icon_btn(
                "open-settings",
                "settings",
                "nav.settings",
                false,
                move || store.set_desktop_tab(DesktopTab::General),
            )),
    )
}

struct Place {
    tab: DesktopTab,
    test_id: &'static str,
    title: &'static str,
    icon: &'static str,
    /// Other words people look for it by.
    also: &'static str,
}

const fn place(
    tab: DesktopTab,
    test_id: &'static str,
    title: &'static str,
    icon: &'static str,
    also: &'static str,
) -> Place {
    Place {
        tab,
        test_id,
        title,
        icon,
        also,
    }
}

/// The settings pages as the sidebar groups them.
const PAGES: [&[Place]; 5] = [
    &[place(
        DesktopTab::General,
        "nav-tab-general",
        "nav.general",
        "settings",
        "language theme dark light startup login code terminal hc herdr 语言 外观 主题 启动 终端 語言 外觀 主題 啟動 終端機",
    )],
    &[
        place(
            DesktopTab::Accounts,
            "nav-tab-accounts",
            "nav.accounts",
            "user-round",
            "sign in claude codex gemini 登录 登入",
        ),
        place(
            DesktopTab::Providers,
            "nav-tab-providers",
            "nav.providers",
            "cpu",
            "provider api key 密钥 金鑰",
        ),
    ],
    &[
        place(
            DesktopTab::Abilities,
            "nav-tab-abilities",
            "nav.abilities",
            "shield-check",
            "allow approve rules 允许 审批 規則 允許",
        ),
        place(
            DesktopTab::Skills,
            "nav-tab-skills",
            "nav.skills",
            "sparkles",
            "",
        ),
        place(
            DesktopTab::Plugins,
            "nav-tab-plugins",
            "nav.plugins",
            "blocks",
            "",
        ),
        place(
            DesktopTab::Mcp,
            "nav-tab-mcp",
            "nav.mcp",
            "plug",
            "mcp server",
        ),
        place(
            DesktopTab::Connections,
            "nav-tab-connections",
            "nav.connections",
            "link-2",
            "notion feishu lark dingtalk google drive onedrive outlook 飞书 钉钉 文档 飛書 釘釘 文件",
        ),
    ],
    &[
        place(
            DesktopTab::Messaging,
            "nav-tab-messaging",
            "nav.messaging",
            "send",
            "wechat wecom feishu lark dingtalk QQ Telegram Discord Slack iMessage Local 微信 企业微信 飞书 钉钉 企業微信 飛書 釘釘",
        ),
        place(
            DesktopTab::Remote,
            "nav-tab-remote",
            "nav.remote",
            "smartphone",
            "pair qr mobile 配对 扫码 配對 掃碼",
        ),
        place(
            DesktopTab::Automation,
            "nav-tab-automation",
            "nav.automation",
            "calendar-clock",
            "daily routine memory dreaming 每天 定时 记忆 定時 記憶",
        ),
    ],
    &[place(
        DesktopTab::Updates,
        "nav-tab-updates",
        "nav.updates",
        "info",
        "version update 版本 更新",
    )],
];

fn settings_sidebar(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    view()
        .flex_1()
        .child(sidebar_header().child(sidebar_menu().child(nav_row(
            "nav-tab-chat",
            "arrow-left",
            "nav.back",
            computed(|| false),
            move || {
                #[cfg(target_os = "macos")]
                if nav.code.is_some_and(|code| code.was_last()) {
                    return store.set_desktop_tab(DesktopTab::Code);
                }
                store.set_desktop_tab(DesktopTab::Chat);
            },
        ))))
        .child(sidebar_content().children(PAGES.map(move |pages| {
            sidebar_group()
                .app_class("py-1")
                .child(sidebar_menu().children(pages.iter().map(move |page| {
                    let tab = page.tab;
                    nav_row(
                        page.test_id,
                        page.icon,
                        page.title,
                        computed(move || {
                            let now = store.read(|s| s.desktop_tab);
                            now == tab || (now == DesktopTab::Device && tab == DesktopTab::Updates)
                        }),
                        move || store.set_desktop_tab(tab),
                    )
                })))
        })))
}

/// Bots, channels, topics, chats, coding agents and settings by name.
fn search_dialog(nav: Nav) -> impl IntoElement {
    let store = nav.store;
    let open = nav.searching;
    #[cfg(target_os = "macos")]
    let code_tasks = {
        let matches = signal(Vec::<crate::tasks::TaskSearchItem>::new());
        let available = computed(move || {
            let code = nav.code?;
            (open.get()
                && store.read(|s| s.desktop_tab) == DesktopTab::Code
                && code::tasks_ready(code))
            .then(|| code.identity())
        });
        let wanted = stored(0u64);
        effect(move || {
            let request = wanted.get() + 1;
            wanted.replace(request);
            matches.set(vec![]);
            if let Some(identity) = available.get() {
                let (answer, receive) = tokio::sync::oneshot::channel();
                store.search_code_tasks(answer);
                spawn(async move {
                    if let Ok(Ok(found)) = receive.await
                        && available.get_untracked() == Some(identity)
                        && request == wanted.get()
                    {
                        matches.set(found);
                    }
                });
            }
        });
        matches
    };
    let items = computed(move || {
        let mut items = Vec::new();
        if !open.get() {
            return items;
        }
        // First on its own side, so that it opens on them.
        #[cfg(target_os = "macos")]
        let coding = nav
            .code
            .map(|code| (store.read(|s| s.desktop_tab), code::search_items(code)));
        #[cfg(target_os = "macos")]
        if let Some((DesktopTab::Code, found)) = &coding {
            items.extend(found.iter().cloned());
            if nav.code.is_some_and(code::tasks_ready) {
                items.extend(code_tasks.get().into_iter().map(|task| {
                    CommandItem::new(
                        format!("task/{}", task.id),
                        format!("{} · {}", task.title, task.project),
                    )
                    .group(tr("code.board"))
                }));
            }
        }
        nav.board.with(|b| {
            items.extend(nav::bots(b).map(|a| {
                CommandItem::new(format!("chat/{}", a.main), a.name.clone()).group(tr("nav.bots"))
            }));
            items.extend(b.channels.iter().map(|g| {
                CommandItem::new(format!("channel/{}", g.id), g.name.clone())
                    .group(tr("nav.channels"))
            }));
            items.extend(b.topics.iter().filter(|t| !t.archived).map(|t| {
                CommandItem::new(format!("topic/{}", t.id), t.title.clone())
                    .group(tr("nav.topics"))
                    .keywords(t.tags.clone())
            }));
        });
        store.read(|s| {
            items.extend(
                s.threads
                    .iter()
                    .filter(|t| t.kind != ThreadKind::Main && !crate::managed::owns(t.id.as_ref()))
                    .map(|t| {
                        CommandItem::new(format!("chat/{}", t.id), thread_name(s, t))
                            .group(tr("nav.chats"))
                    }),
            );
        });
        #[cfg(target_os = "macos")]
        if let Some((tab, found)) = coding
            && tab != DesktopTab::Code
        {
            items.extend(found);
        }
        items.push(CommandItem::new("home/", tr("nav.home")).group(tr("nav.settings")));
        items.extend(PAGES.iter().copied().flatten().map(|page| {
            CommandItem::new(format!("page/{}", page.tab.id()), tr(page.title))
                .group(tr("nav.settings"))
                .keywords(page.also.split(' ').map(str::to_owned).collect::<Vec<_>>())
        }));
        items
    });
    command_dialog()
        .dialog_test_id("desktop-quick-dialog")
        .open(open)
        .on_open_change(move |next: &bool| open.set(*next))
        .placeholder(move || Some(tr("nav.goto")))
        .empty_text(move || Some(tr("nav.noMatch")))
        .accessibility_label(move || Some(tr("nav.search")))
        .items(items)
        .on_select(move |key: &SharedString| {
            open.set(false);
            let Some((kind, id)) = key.split_once('/') else {
                return;
            };
            #[cfg(target_os = "macos")]
            if nav
                .code
                .is_some_and(|code| code::open_found(nav, code, kind, id))
            {
                return;
            }
            match kind {
                "chat" => nav.open_chat(id),
                "channel" => nav.open_channel(Some(id.to_owned()), None),
                "topic" => nav.open_topic(id),
                "home" => nav.open_home(),
                _ => {
                    if let Some(page) = PAGES.iter().copied().flatten().find(|p| p.tab.id() == id) {
                        store.set_desktop_tab(page.tab);
                    }
                }
            }
        })
}

/// One chat in a list: its bot's face, its name and state.
fn thread_row(
    nav: Nav,
    test_id: &'static str,
    thread: Memo<Option<ThreadSummary>>,
    name: fn(&BokiState, &ThreadSummary) -> SharedString,
) -> impl IntoElement {
    let store = nav.store;
    let title = computed(move || {
        thread.with(|t| {
            t.as_ref()
                .map(|t| store.read(|s| name(s, t)))
                .unwrap_or_default()
        })
    });
    let bot = computed(move || {
        nav.board.with(|b| {
            thread.with(|t| {
                t.as_ref()
                    .and_then(|t| b.thread_bots.get(t.id.as_str()))
                    .map(|id| SharedString::from(id.clone()))
                    .unwrap_or_default()
            })
        })
    });
    line_row(
        test_id,
        thread_line(thread, title, computed(|| false)),
        false,
        face(bot, false),
        unread_dot(computed(move || {
            thread.with(|t| t.as_ref().is_some_and(|t| t.unread))
        })),
        move || {
            if let Some(id) = thread.with_untracked(|t| t.as_ref().map(|t| t.id.clone())) {
                nav.open_chat(&id);
            }
        },
    )
}
