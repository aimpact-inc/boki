//! Settings → Tools: the servers bots get tools from, whether each answers, which tools it has, and
//! which of them never ask.

use nsh_core::prelude::*;
use tokio::sync::oneshot;

use super::abilities::{bots_pick, lost_tools};
use super::settings::{blank, clear, host_of, list_or_empty, trouble};
use crate::store::{
    BokiState, BokiStore, DesktopTab, Done, McpOwner, McpProblem, McpServerRecord, McpState,
};
use crate::trf;
use crate::ui::{
    MenuAction, StatusLook, caption, confirm, empty, form_field, held_dialog, icon_tile, inner_row,
    label_strong, notice, open_btn, page, primary_btn, quiet_btn, row, row_menu, row_open,
    row_state, say, secret_input, summary, text_input, toggle_named, tr,
};

/// What went wrong with a server, in a few words.
pub fn problem(p: McpProblem) -> SharedString {
    tr(match p {
        McpProblem::SignIn => "mcp.refused",
        McpProblem::Unreachable => "mcp.unreachable",
        McpProblem::Other => "mcp.trouble",
    })
}

/// A server as its row needs it. What changes while the row is open is read inside the row, so
/// that it does not start over with every switch.
#[derive(Clone, PartialEq)]
struct Server {
    id: SharedString,
    name: SharedString,
    url: SharedString,
    owner: McpOwner,
}

impl Server {
    fn state(&self, s: &BokiState) -> Option<McpState> {
        s.mcp_servers
            .iter()
            .find(|m| m.id == self.id)
            .and_then(|m| s.mcp_state(m))
            .cloned()
    }
}

impl From<&McpServerRecord> for Server {
    fn from(m: &McpServerRecord) -> Self {
        Self {
            id: m.id.clone(),
            name: m.name.clone(),
            url: m.url.clone(),
            owner: m.owner.clone(),
        }
    }
}

/// A tool of a server.
#[derive(Clone, PartialEq)]
struct Tool {
    name: SharedString,
    about: SharedString,
}

/// What the server has, and what is always allowed although it does not say that it has it: that
/// can be taken back even while the server is away.
fn tools_of(s: &BokiState, server: &Server) -> Vec<Tool> {
    let state = server.state(s);
    let answered = matches!(state, Some(McpState::Ready(_)));
    let mut tools: Vec<_> = match state {
        Some(McpState::Ready(tools)) => tools
            .into_iter()
            .map(|t| Tool {
                name: t.name,
                about: t.about,
            })
            .collect(),
        _ => Vec::new(),
    };
    for entry in s
        .mcp_allowlist
        .iter()
        .filter(|e| e.server_url == server.url)
    {
        if !tools.iter().any(|t| t.name == entry.tool_name) {
            tools.push(Tool {
                name: entry.tool_name.clone(),
                about: if answered {
                    tr("mcp.gone")
                } else {
                    SharedString::default()
                },
            });
        }
    }
    tools
}

/// What the page's rows share.
#[derive(Clone, Copy)]
struct Page {
    store: BokiStore,
    /// The servers whose tools are shown, by id.
    open: Signal<Vec<SharedString>>,
    /// The server that gets another token.
    token_of: Signal<Option<Server>>,
}

pub fn tools_page(store: BokiStore) -> impl IntoElement {
    let servers = computed(move || {
        store.read(|s| s.mcp_servers.iter().map(Server::from).collect::<Vec<_>>())
    });
    let at = Page {
        store,
        open: signal(Vec::new()),
        token_of: signal(None),
    };
    let adding = signal(false);
    // Once for each visit: a server that keeps failing is not asked over and over.
    untracked(|| store.retry_mcp());
    effect(move || {
        let unseen = store.unseen_mcp();
        untracked(|| {
            for id in unseen {
                store.look_at_mcp(&id);
            }
        });
    });
    let add_button = move || {
        primary_btn(
            "desktop-mcp-new-btn",
            move || tr("mcp.add"),
            false,
            move || adding.set(true),
        )
    };
    page(
        "desktop-mcp-panel",
        "nav.mcp",
        when(move || servers.with(|s| !s.is_empty()), add_button),
        view()
            .app_class("gap-8")
            .child(trouble(store))
            .child(list_or_empty(
                servers,
                move |server| server_row(at, server),
                move || empty("plug", "mcp.empty", add_button()),
            ))
            .child(lost_tools(store))
            .child(add_dialog(at, adding))
            .child(dynamic(move || match at.token_of.get() {
                Some(server) => untracked(move || token_dialog(at, server).into_element()),
                None => view().into_element(),
            })),
    )
}

fn server_row(at: Page, server: Server) -> impl IntoElement {
    let store = at.store;
    let (of_state, of_tools) = (server.clone(), server.clone());
    let state = computed(move || store.read(|s| of_state.state(s)));
    let tools = computed(move || store.read(|s| tools_of(s, &of_tools)));
    let failed = computed(move || {
        state.with(|s| match s {
            Some(McpState::Failed(p)) => Some(*p),
            _ => None,
        })
    });
    let look = move || {
        state.with(|s| match s {
            Some(McpState::Checking) => StatusLook::BUSY,
            Some(McpState::Failed(_)) => StatusLook::ATTENTION,
            Some(McpState::Ready(_)) | None => StatusLook::QUIET,
        })
    };
    let place = match &server.owner {
        McpOwner::Plugin(name) => format!("{name} · {}", host_of(&server.url)).into(),
        McpOwner::User | McpOwner::App => host_of(&server.url),
    };
    let detail = move || {
        state.with(|s| match s {
            Some(McpState::Checking) => tr("mcp.checking"),
            Some(McpState::Failed(p)) => problem(*p),
            Some(McpState::Ready(t)) if t.is_empty() => tr("mcp.noTools"),
            Some(McpState::Ready(_)) | None => place.clone(),
        })
    };
    let (opened, changed) = (server.id.clone(), server.id.clone());
    let shown = computed(move || {
        at.open.with(|open| open.contains(&opened)) && tools.with(|t| !t.is_empty())
    });
    let help = server.clone();
    let called = server.name.clone();
    let line = row()
        .child(icon_tile("plug"))
        .child(row_state(server.name.clone(), look, detail))
        .child(dynamic(move || {
            let help = help.clone();
            match failed.get() {
                Some(p) => untracked(move || next_step(at, help, p).into_element()),
                None => view().into_element(),
            }
        }))
        .child(when(
            move || tools.with(|t| !t.is_empty()),
            move || {
                let (called, changed) = (called.clone(), changed.clone());
                let many = move || count(tools.with(Vec::len));
                open_btn(
                    "desktop-mcp-tools",
                    many,
                    move || SharedString::from(format!("{called}: {}", many())),
                    shown,
                    move |next| {
                        at.open.update(|open| {
                            open.retain(|id| *id != changed);
                            if next {
                                open.push(changed.clone());
                            }
                        });
                    },
                )
            },
        ))
        .child(bots_pick(store, server.id.clone(), server.url.clone()))
        .child(server_menu(at, server.clone()));
    row_open(
        "desktop-mcp-card",
        shown,
        line,
        tool_list(store, server.url, tools),
    )
}

fn count(tools: usize) -> SharedString {
    if tools == 1 {
        tr("mcp.oneTool")
    } else {
        trf!("mcp.tools", count = tools)
    }
}

/// The one thing that may help a server that failed.
fn next_step(at: Page, server: Server, p: McpProblem) -> impl IntoElement {
    let store = at.store;
    match (p, &server.owner) {
        (McpProblem::SignIn, McpOwner::User) => quiet_btn(
            "desktop-mcp-token-btn",
            || tr("mcp.newToken"),
            false,
            move || at.token_of.set(Some(server.clone())),
        )
        .into_element(),
        (McpProblem::SignIn, McpOwner::App) => quiet_btn(
            "desktop-mcp-sign-in-btn",
            || tr("accounts.signIn"),
            false,
            move || store.set_desktop_tab(DesktopTab::Connections),
        )
        .into_element(),
        _ => quiet_btn(
            "desktop-mcp-retry-btn",
            || tr("action.retry"),
            false,
            move || store.look_at_mcp(&server.id),
        )
        .into_element(),
    }
}

fn server_menu(at: Page, server: Server) -> impl IntoElement {
    let store = at.store;
    let name = server.name.clone();
    let again = server.id.clone();
    let mut actions = vec![MenuAction::new(
        "desktop-mcp-check-btn",
        "apps.check",
        "refresh-cw",
        move || store.look_at_mcp(&again),
    )];
    match &server.owner {
        McpOwner::User => {
            let of = server.clone();
            actions.push(MenuAction::new(
                "desktop-mcp-token-item",
                "mcp.newToken",
                "key-round",
                move || at.token_of.set(Some(of.clone())),
            ));
            actions.push(
                MenuAction::new("desktop-mcp-remove-btn", "mcp.remove", "power", move || {
                    let id = server.id.clone();
                    confirm(
                        trf!("mcp.removeAsk", name = &server.name),
                        None,
                        tr("mcp.remove"),
                        move || store.remove_remote_mcp(&id),
                    );
                })
                .destructive(),
            );
        }
        // Whoever added it takes it away.
        McpOwner::Plugin(_) => actions.push(MenuAction::new(
            "desktop-mcp-plugin-item",
            "mcp.inPlugins",
            "blocks",
            move || store.set_desktop_tab(DesktopTab::Plugins),
        )),
        McpOwner::App => actions.push(MenuAction::new(
            "desktop-mcp-app-item",
            "mcp.inApps",
            "link-2",
            move || store.set_desktop_tab(DesktopTab::Connections),
        )),
    }
    row_menu(
        "desktop-mcp-menu",
        move || SharedString::from(format!("{} {name}", tr("action.more"))),
        actions,
    )
}

fn tool_list(store: BokiStore, url: SharedString, tools: Memo<Vec<Tool>>) -> impl IntoElement {
    view()
        .child(
            view()
                .app_class("flex-row justify-end py-1")
                .child(caption(|| tr("mcp.allowed"))),
        )
        .child(dynamic(move || {
            let (tools, url) = (tools.get(), url.clone());
            untracked(move || {
                view()
                    .children(
                        tools
                            .into_iter()
                            .map(move |tool| tool_row(store, url.clone(), tool)),
                    )
                    .into_element()
            })
        }))
}

fn tool_row(store: BokiStore, url: SharedString, tool: Tool) -> impl IntoElement {
    let Tool { name, about } = tool;
    let allowed = {
        let (url, name) = (url.clone(), name.clone());
        computed(move || {
            store.read(|s| {
                s.mcp_allowlist
                    .iter()
                    .any(|e| e.server_url == url && e.tool_name == name)
            })
        })
    };
    let called = name.clone();
    inner_row()
        .test_id("desktop-mcp-tool")
        .child(
            view()
                .app_class("min-w-0 flex-1 gap-0.5")
                .child(label_strong(name.clone()))
                .child((!about.is_empty()).then(|| summary(about).into_element())),
        )
        .child(toggle_named(
            "desktop-mcp-allow-switch",
            move || trf!("mcp.allowNamed", name = &called),
            allowed,
            false,
            move |on| {
                if on {
                    store.allow_mcp_tool(&url, &name);
                } else {
                    store.revoke_mcp_tool(&url, &name);
                }
            },
        ))
}

/// A form that waits for its answer: why it was refused stands over what was typed.
#[derive(Clone, Copy)]
struct Asking {
    waits: Signal<bool>,
    refused: Signal<Option<SharedString>>,
    owner: Owner,
}

impl Asking {
    fn new() -> Self {
        Self {
            waits: signal(false),
            refused: signal(None),
            owner: Owner::current(),
        }
    }

    fn ask(self, ask: impl FnOnce(Done), then: impl Fn() + 'static) {
        self.waits.set(true);
        self.refused.set(None);
        let (done, answer) = oneshot::channel();
        ask(done);
        self.owner.run(|| {
            spawn(async move {
                let result = answer.await;
                self.waits.set(false);
                match result {
                    Ok(Ok(())) => then(),
                    Ok(Err(why)) => self.refused.set(Some(say(&why))),
                    Err(_) => self.refused.set(Some(tr("said.couldNot"))),
                }
            });
        });
    }

    fn answer(self) -> impl IntoElement {
        when(
            move || self.refused.with(Option::is_some),
            move || {
                notice(
                    "desktop-mcp-refused",
                    "triangle-alert",
                    true,
                    move || self.refused.get().unwrap_or_default(),
                    view(),
                )
            },
        )
    }
}

fn add_dialog(at: Page, adding: Signal<bool>) -> impl IntoElement {
    let store = at.store;
    let name = signal(SharedString::default());
    let url = signal(SharedString::default());
    let token = signal(SharedString::default());
    let asking = Asking::new();
    effect(move || {
        if adding.get() {
            clear(&[name, url, token]);
            asking.refused.set(None);
        }
    });
    held_dialog(
        "desktop-mcp-dialog",
        || tr("mcp.add"),
        adding,
        move || adding.set(false),
        ("desktop-mcp-add-btn", || tr("action.add")),
        move || asking.waits.get() || blank(name) || blank(url),
        move || {
            let secret = token.get_untracked();
            let id = SharedString::from(name.get_untracked().trim().to_owned());
            asking.ask(
                |done| {
                    store.add_remote_mcp(
                        &id,
                        &url.get_untracked(),
                        (!secret.trim().is_empty()).then_some(secret.as_ref()),
                        done,
                    );
                },
                {
                    let id = id.clone();
                    move || {
                        // Its tools show as soon as it answers.
                        at.open.update(|open| open.push(id.clone()));
                        adding.set(false);
                    }
                },
            );
        },
        view()
            .app_class("gap-4")
            .child(asking.answer())
            .child(form_field(
                "mcp.name",
                text_input("desktop-mcp-name-input", "mcp.name", "docs", true, name),
            ))
            .child(form_field(
                "mcp.url",
                text_input("desktop-mcp-url-input", "mcp.url", "https://", true, url),
            ))
            .child(form_field(
                "mcp.tokenIfAny",
                secret_input("desktop-mcp-token-input", "mcp.token", token),
            )),
    )
}

fn token_dialog(at: Page, server: Server) -> impl IntoElement {
    let store = at.store;
    let token = signal(SharedString::default());
    let asking = Asking::new();
    let title = server.name.clone();
    held_dialog(
        "desktop-mcp-token-dialog",
        move || trf!("mcp.tokenOf", name = &title),
        true,
        move || at.token_of.set(None),
        ("desktop-mcp-token-save-btn", || tr("action.save")),
        move || asking.waits.get() || blank(token),
        move || {
            let id = server.id.clone();
            asking.ask(
                |done| store.set_mcp_token(&id, &token.get_untracked(), done),
                {
                    let id = id.clone();
                    move || {
                        clear(&[token]);
                        store.look_at_mcp(&id);
                        at.token_of.set(None);
                    }
                },
            );
        },
        view()
            .app_class("gap-4")
            .child(asking.answer())
            .child(form_field(
                "mcp.token",
                secret_input("desktop-mcp-new-token-input", "mcp.token", token),
            )),
    )
}
