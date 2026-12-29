//! Settings → Permissions: which bots start work by themselves, and what the owner allowed for
//! good.

use byok_bot_collaboration::rules::{Mode, Rule, Scope, Standing, Target};
use nsh_core::prelude::*;

use super::nav::{active_bots, board_busy, bot_name};
use super::settings::{host_of, list_or_empty};
use crate::board::{BoardAction, Control};
use crate::connectors::{Provider, State, outlook};
use crate::store::{BokiState, BokiStore};
use crate::trf;
use crate::ui::{
    Pick, caption, empty, face, icon_tile, page, pick_btn, quiet_btn, row, row_text, say, section,
    toggle, tr,
};

fn manage(store: BokiStore, control: Control) {
    store.board_action(BoardAction::Manage(control));
}

pub fn abilities_page(store: BokiStore) -> impl IntoElement {
    let bots = computed(move || {
        store.read(|s| {
            active_bots(&s.board)
                .map(|a| (a.id.clone(), a.name.clone(), a.mode))
                .collect::<Vec<_>>()
        })
    });
    let rules = computed(move || {
        store.read(|s| {
            s.board
                .automation
                .rules
                .iter()
                .map(|rule| {
                    let who = match rule.scope() {
                        Scope::All => None,
                        Scope::Bot(id) => Some(bot_name(&s.board, id.as_str())),
                    };
                    (rule.clone(), who)
                })
                .collect::<Vec<_>>()
        })
    });
    page(
        "abilities-page",
        "nav.abilities",
        view(),
        view()
            .app_class("gap-8")
            .child(section(
                "abilities.alone",
                list_or_empty(
                    bots,
                    move |(id, name, mode)| {
                        let on = mode == Mode::Auto;
                        row()
                            .child(face(SharedString::from(id.clone()), false))
                            .child(row_text(SharedString::from(name), move || {
                                tr(if on {
                                    "abilities.starts"
                                } else {
                                    "abilities.waits"
                                })
                            }))
                            .child(toggle(
                                "bot-auto",
                                "abilities.alone",
                                on,
                                move || board_busy(store),
                                move |on| {
                                    manage(
                                        store,
                                        Control::Mode {
                                            bot: id.clone(),
                                            mode: if on { Mode::Auto } else { Mode::Observe },
                                        },
                                    );
                                },
                            ))
                    },
                    || empty("bot", "abilities.noBots", view()),
                ),
            ))
            .child(section(
                "mcp.allowed",
                list_or_empty(
                    rules,
                    move |(rule, who)| rule_row(store, rule, who),
                    || caption(move || tr("mcp.none")),
                ),
            )),
    )
}

fn rule_row(store: BokiStore, rule: Rule, who: Option<SharedString>) -> impl IntoElement {
    let account = match rule.target() {
        Target::NoAccount => None,
        Target::Connection { label, .. } => Some(label.clone()),
    };
    row()
        .test_id("rule-row")
        .child(icon_tile("shield-check"))
        .child(row_text(
            SharedString::from(rule.action().to_owned()),
            move || {
                let who = who.clone().unwrap_or_else(|| tr("abilities.everyBot"));
                match &account {
                    Some(account) => format!("{who} · {account}").into(),
                    None => who,
                }
            },
        ))
        .child(quiet_btn(
            "rule-revoke",
            move || tr("mcp.revoke"),
            move || board_busy(store),
            move || manage(store, Control::Revoke(rule.clone())),
        ))
}

/// Which bots may use a tool: their names, and a choice of any of them.
pub fn bots_pick(store: BokiStore, id: SharedString, url: SharedString) -> impl IntoElement {
    let bots = computed(move || {
        store.read(|s| {
            s.board
                .agents
                .iter()
                .filter(|a| a.standing != Standing::Archived)
                .map(|a| {
                    let on = s
                        .board
                        .automation
                        .tools
                        .get(&a.id)
                        .and_then(|t| t.get(id.as_ref()))
                        .is_some_and(|v| v == url.as_ref());
                    (a.id.clone(), a.name.clone(), on, id.clone(), url.clone())
                })
                .collect::<Vec<_>>()
        })
    });
    dynamic(move || {
        let bots = bots.get();
        let using: Vec<_> = bots.iter().filter(|b| b.2).map(|b| b.1.as_str()).collect();
        let title = if using.is_empty() {
            tr("abilities.nobody")
        } else {
            using.join(", ").into()
        };
        pick_btn(
            "mcp-bots",
            false,
            title,
            bots.into_iter()
                .map(|(bot, name, on, id, url)| {
                    Pick::choice(name, on, move || {
                        manage(
                            store,
                            Control::Tool {
                                bot: bot.clone(),
                                id: id.to_string(),
                                url: url.to_string(),
                                attach: !on,
                            },
                        );
                    })
                })
                .collect(),
        )
    })
}

/// A tool as one bot has it.
#[derive(Clone, PartialEq)]
pub struct Tool {
    pub id: String,
    pub url: String,
    pub name: SharedString,
    pub about: SharedString,
    pub on: bool,
    /// The bot was given it, and it is gone or moved.
    pub lost: bool,
}

/// Everything `bot` may be given, and what it was given that is gone.
pub fn tools_of(s: &BokiState, bot: &str) -> Vec<Tool> {
    let given = s.board.automation.tools.get(bot);
    let has = |id: &str, url: &str| given.and_then(|t| t.get(id)).is_some_and(|v| v == url);
    let mut tools: Vec<_> = s
        .mcp_servers
        .iter()
        .map(|m| Tool {
            on: has(&m.id, &m.url),
            id: m.id.to_string(),
            url: m.url.to_string(),
            name: m.name.clone(),
            about: host_of(&m.url),
            lost: false,
        })
        .collect();
    let mail = say(Provider::Outlook.title());
    if let Some(State::Connected { account, profile }) = s.connections.get(&Provider::Outlook) {
        let url = outlook::binding(profile);
        tools.push(Tool {
            on: has(outlook::ID, &url),
            id: outlook::ID.to_owned(),
            url,
            name: mail.clone(),
            about: account.clone().into(),
            lost: false,
        });
    }
    for (id, url) in given.into_iter().flatten() {
        if !tools.iter().any(|t| t.id == *id && t.url == *url) {
            tools.push(Tool {
                name: if id == outlook::ID {
                    mail.clone()
                } else {
                    SharedString::from(id.clone())
                },
                id: id.clone(),
                url: url.clone(),
                about: SharedString::default(),
                on: true,
                lost: true,
            });
        }
    }
    tools
}

/// Tools a bot was given that are gone or moved, and the way to forget them.
pub fn lost_tools(store: BokiStore) -> impl IntoElement {
    let lost = computed(move || {
        store.read(|s| {
            s.board
                .agents
                .iter()
                .filter_map(|a| Some((a, s.board.automation.tools.get(&a.id)?)))
                .flat_map(|(a, tools)| {
                    tools
                        .iter()
                        .filter(|(id, url)| {
                            // Outlook is no server: it stands under Apps.
                            id.as_str() != outlook::ID
                                && !s
                                    .mcp_servers
                                    .iter()
                                    .any(|m| m.id == id.as_str() && m.url == url.as_str())
                        })
                        .map(|(id, url)| (a.id.clone(), a.name.clone(), id.clone(), url.clone()))
                })
                .collect::<Vec<_>>()
        })
    });
    list_or_empty(
        lost,
        move |(bot, name, id, url)| {
            let tool = id.clone();
            row()
                .child(icon_tile("triangle-alert"))
                .child(row_text(SharedString::from(id.clone()), move || {
                    trf!("abilities.lost", name = &name)
                }))
                .child(quiet_btn(
                    "disconnect-unavailable-tool",
                    move || tr("action.remove"),
                    move || board_busy(store),
                    move || {
                        manage(
                            store,
                            Control::Tool {
                                bot: bot.clone(),
                                id: tool.clone(),
                                url: url.clone(),
                                attach: false,
                            },
                        );
                    },
                ))
        },
        view,
    )
}
