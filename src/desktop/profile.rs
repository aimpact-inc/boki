//! A bot's profile beside its chat: who it is, the tools it may use, and what it remembers.

use nsh_core::prelude::*;
use nsh_design::{
    TabsValue, accordion, accordion_item, tabs, tabs_content, tabs_list, tabs_trigger,
};

use super::abilities::{Tool, tools_of};
use super::automation::{night_of, tidy_controls};
use super::bots;
use super::nav::{Nav, ProfileTab};
use super::settings::list_or_empty;
use crate::board::{Agent, BoardAction, Control};
use crate::connectors::Provider;
use crate::store::DesktopTab;
use crate::ui::{
    bar_title, caption, empty, face, form_field, icon_btn, icon_tile, inset_bar, label,
    primary_btn, prose, quiet_btn, row, row_text, rows, say, section_with, text_area, text_input,
    toggle, tr,
};

/// What a bot always has in mind; its other files are notes.
const RESIDENT: &str = "MEMORY.md";
/// Room for about eight lines of what it does; the field grows with more.
const WORDS_PT: f32 = 176.0;

/// The profile of the bot whose chat is shown.
pub fn pane(nav: Nav) -> impl IntoElement {
    let bot = computed(move || nav.active().map(|b| b.id));
    view()
        .test_id("bot-profile")
        .flex_1()
        .child(
            inset_bar()
                .child(dynamic(move || match bot.get() {
                    Some(id) => view()
                        .app_class("pl-1")
                        .child(face(SharedString::from(id), true))
                        .into_element(),
                    None => view().into_element(),
                }))
                .child(bar_title(move || {
                    SharedString::from(nav.active().map(|b| b.name).unwrap_or_default())
                }))
                .child(icon_btn(
                    "profile-close",
                    "x",
                    "action.close",
                    false,
                    move || nav.profile.set(None),
                )),
        )
        // What is being written belongs to one bot, and outlives every other change of the board.
        .child(dynamic(move || match bot.get() {
            Some(id) => untracked(move || sheet(nav, id).into_element()),
            None => view().into_element(),
        }))
}

fn sheet(nav: Nav, id: String) -> impl IntoElement {
    let bot = {
        let id = id.clone();
        computed(move || {
            nav.board
                .with(|b| b.agents.iter().find(|a| a.id == id).cloned())
        })
    };
    let (name, words) = bot.with_untracked(|b| {
        b.as_ref()
            .map(|b| (b.name.clone(), b.instructions.clone()))
            .unwrap_or_default()
    });
    let name = signal(SharedString::from(name));
    let words = signal(SharedString::from(words));
    let tab = |tab: ProfileTab, test_id: &'static str, key: &'static str| {
        tabs_trigger()
            .test_id(test_id)
            .value(tab.id())
            .child(text(move || tr(key)))
    };
    let body = |tab: ProfileTab, content: AnyElement| {
        tabs_content()
            .value(tab.id())
            .app_class("min-h-0 flex-1")
            .child(
                scroll()
                    .app_class("flex-1")
                    .child(view().app_class("gap-6 px-4 pt-2 pb-6").child(content)),
            )
    };
    let (of_tools, of_memory) = (id.clone(), id.clone());
    tabs()
        .app_class("min-h-0 flex-1 gap-2")
        .value(move || TabsValue::from(nav.profile.get().unwrap_or_default().id()))
        .on_value_change(move |next: &SharedString| {
            nav.profile.set(Some(ProfileTab::named(next)));
        })
        .child(
            view().app_class("px-4 pt-1").child(
                tabs_list()
                    .accessibility_label(move || Some(tr("profile.sections")))
                    .child(tab(
                        ProfileTab::Persona,
                        "profile-tab-persona",
                        "profile.persona",
                    ))
                    .child(tab(ProfileTab::Tools, "profile-tab-tools", "nav.mcp"))
                    .child(tab(
                        ProfileTab::Memory,
                        "profile-tab-memory",
                        "profile.memory",
                    )),
            ),
        )
        .child(body(
            ProfileTab::Persona,
            dynamic(move || {
                let id = id.clone();
                untracked(move || persona(nav, id, bot, name, words).into_element())
            })
            .into_element(),
        ))
        .child(body(
            ProfileTab::Tools,
            dynamic(move || {
                let id = of_tools.clone();
                untracked(move || tools(nav, id).into_element())
            })
            .into_element(),
        ))
        .child(body(
            ProfileTab::Memory,
            dynamic(move || {
                let id = of_memory.clone();
                untracked(move || memory(nav, id).into_element())
            })
            .into_element(),
        ))
}

/// Its name, what it does and how it talks, what it thinks with, and whether it starts by itself.
fn persona(
    nav: Nav,
    id: String,
    bot: Memo<Option<Agent>>,
    name: Signal<SharedString>,
    words: Signal<SharedString>,
) -> impl IntoElement {
    let changed = computed(move || {
        bot.with(|b| {
            b.as_ref().is_some_and(|b| {
                name.with(|n| n.trim() != b.name) || words.with(|w| w.as_ref() != b.instructions)
            })
        })
    });
    let auto = computed(move || {
        bot.with(|b| {
            b.as_ref()
                .is_some_and(|b| b.mode == byok_bot_collaboration::rules::Mode::Auto)
        })
    });
    let modes = id.clone();
    view()
        .app_class("gap-4")
        .child(form_field(
            "bots.name",
            text_input("profile-name", "bots.name", "bots.nameExample", false, name),
        ))
        .child(form_field(
            "bots.role",
            text_area(
                "profile-instructions",
                "bots.role",
                "bots.roleExample",
                words,
            )
            .min_h(px(WORDS_PT)),
        ))
        .child(when(
            move || changed.get(),
            move || {
                let id = id.clone();
                view()
                    .app_class("flex-row justify-end gap-2")
                    .child(quiet_btn(
                        "profile-revert",
                        move || tr("action.cancel"),
                        move || nav.busy(),
                        move || {
                            if let Some(b) = bot.get_untracked() {
                                name.set(b.name.into());
                                words.set(b.instructions.into());
                            }
                        },
                    ))
                    .child(primary_btn(
                        "profile-save",
                        move || tr("action.save"),
                        move || nav.busy() || name.with(|n| n.trim().is_empty()),
                        move || {
                            nav.act(BoardAction::Bot {
                                id: id.clone(),
                                name: name.get_untracked().trim().to_owned(),
                                instructions: words.get_untracked().to_string(),
                                edit: true,
                            });
                        },
                    ))
            },
        ))
        .child(
            rows()
                .child(
                    row()
                        .child(icon_tile("cpu"))
                        .child(row_text(
                            move || tr("profile.model"),
                            SharedString::default(),
                        ))
                        .child(bots::model_pick(nav, "profile-model", false)),
                )
                .child(
                    row()
                        .child(icon_tile("zap"))
                        .child(row_text(
                            move || tr("profile.alone"),
                            move || {
                                tr(if auto.get() {
                                    "abilities.starts"
                                } else {
                                    "abilities.waits"
                                })
                            },
                        ))
                        .child(toggle(
                            "profile-auto",
                            "profile.alone",
                            auto,
                            move || nav.busy(),
                            move |on| {
                                use byok_bot_collaboration::rules::Mode;
                                nav.manage(Control::Mode {
                                    bot: modes.clone(),
                                    mode: if on { Mode::Auto } else { Mode::Observe },
                                });
                            },
                        )),
                ),
        )
}

/// The tools it may use, each with its switch, and the skills that every bot has.
fn tools(nav: Nav, id: String) -> impl IntoElement {
    let store = nav.store;
    let of = id.clone();
    let tools = computed(move || store.read(|s| tools_of(s, &of)));
    let skills = computed(move || {
        store.read(|s| {
            s.skills
                .iter()
                .map(|skill| (skill.name.clone(), skill.description.clone()))
                .collect::<Vec<_>>()
        })
    });
    let manage = move |test_id: &'static str, tab: DesktopTab| {
        quiet_btn(
            test_id,
            move || tr("profile.manage"),
            false,
            move || store.set_desktop_tab(tab),
        )
    };
    let bot = stored(id);
    effect(move || {
        untracked(|| {
            store.check_connections([Provider::Outlook]);
            store.retry_mcp();
        })
    });
    view()
        .app_class("gap-6")
        .child(section_with(
            "nav.mcp",
            manage("profile-tools-manage", DesktopTab::Mcp),
            list_or_empty(
                tools,
                move |tool| tool_row(nav, bot.with(|id| id.clone()), tool),
                || empty("plug", "mcp.empty", view()),
            ),
        ))
        .child(when(
            move || skills.with(|s| !s.is_empty()),
            move || {
                section_with(
                    "profile.skills",
                    manage("profile-skills-manage", DesktopTab::Skills),
                    list_or_empty(
                        skills,
                        |(name, about)| {
                            row()
                                .child(icon_tile("sparkles"))
                                .child(row_text(name, about))
                        },
                        view,
                    ),
                )
            },
        ))
}

fn tool_row(nav: Nav, bot: String, tool: Tool) -> impl IntoElement {
    let Tool {
        id,
        url,
        name,
        about,
        on,
        lost,
    } = tool;
    row()
        .test_id("profile-tool")
        .child(icon_tile(if lost { "triangle-alert" } else { "plug" }))
        .child(row_text(name, move || {
            if lost {
                tr("profile.lost")
            } else {
                about.clone()
            }
        }))
        .child(toggle(
            "profile-tool-switch",
            "profile.allowTool",
            on,
            move || nav.busy(),
            move |on| {
                nav.manage(Control::Tool {
                    bot: bot.clone(),
                    id: id.clone(),
                    url: url.clone(),
                    attach: on,
                });
            },
        ))
}

/// What it always has in mind, its notes, a search over both, and the nightly tidying.
fn memory(nav: Nav, id: String) -> impl IntoElement {
    let store = nav.store;
    let query = signal(SharedString::default());
    let of = stored(id.clone());
    let read = move || {
        store.read_memory(
            of.with(|id| id.clone()),
            query.get_untracked().trim().to_owned(),
        );
    };
    effect(move || untracked(read));
    let found = computed(move || {
        let view = store.read(|s| s.memory_view.clone())?;
        of.with(|id| *id == view.bot)
            .then_some((!view.query.is_empty(), view.result?))
    });
    let night = {
        let id = id.clone();
        computed(move || nav.board.with(|b| night_of(b, &id)))
    };
    view()
        .app_class("gap-6")
        .child(
            view()
                .app_class("flex-row items-center gap-2")
                .child(
                    view()
                        .app_class("min-w-0 flex-1")
                        .on_key_down(move |e: &KeyEvent| {
                            if e.key == "Enter" {
                                read();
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
                    read,
                )),
        )
        .child(dynamic(move || match found.get() {
            None => view()
                .app_class("flex-row items-center gap-2")
                .child(crate::corgi::Scene::Search.sticker(48.0))
                .child(caption(move || tr("memory.reading")))
                .into_element(),
            Some((_, Err(err))) => label(say(&err)).into_element(),
            Some((_, Ok(files))) if files.is_empty() => {
                caption(move || tr("memory.none")).into_element()
            }
            Some((true, Ok(hits))) => view()
                .app_class("gap-4")
                .children(hits.into_iter().map(|(path, line)| {
                    view()
                        .app_class("gap-0.5")
                        .child(caption(move || title(&path)))
                        .child(label(line))
                }))
                .into_element(),
            Some((false, Ok(files))) => untracked(move || remembered(files).into_element()),
        }))
        .child(
            rows().child(
                row()
                    .child(icon_tile("moon"))
                    .child(row_text(
                        move || tr("schedule.tidy"),
                        SharedString::default(),
                    ))
                    .child(dynamic(move || {
                        let (id, night) = (id.clone(), night.get());
                        untracked(move || tidy_controls(nav, id, night).into_element())
                    })),
            ),
        )
}

fn remembered(files: Vec<(String, String)>) -> impl IntoElement {
    let (resident, notes): (Vec<_>, Vec<_>) =
        files.into_iter().partition(|(path, _)| path == RESIDENT);
    let part = |key: &'static str, body: AnyElement| section_with(key, view(), body);
    view()
        .test_id("profile-memory")
        .app_class("gap-6")
        .children(
            resident
                .into_iter()
                .filter(|(_, words)| !words.trim().is_empty())
                .map(|(_, words)| {
                    part(
                        "memory.always",
                        prose(SharedString::from(words), None).into_element(),
                    )
                }),
        )
        .child((!notes.is_empty()).then(|| {
            part(
                "memory.notes",
                accordion()
                    .multiple(true)
                    .children(notes.into_iter().map(|(path, words)| {
                        accordion_item()
                            .title(title(&path))
                            .value(SharedString::from(path))
                            .child(prose(SharedString::from(words), None))
                    }))
                    .into_element(),
            )
        }))
}

/// How a file of the memory is called: no folder and no ending.
fn title(path: &str) -> SharedString {
    if path == RESIDENT {
        return tr("memory.always");
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    SharedString::from(name.strip_suffix(".md").unwrap_or(name).to_owned())
}
