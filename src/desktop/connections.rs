//! User-initiated desktop connections. Only display labels, challenge URLs and state reach NSH.
use crate::{
    connectors::{Action, Problem, Provider, State},
    store::BokiStore,
    ui::{locale::l, *},
};
use nsh_core::prelude::*;
use nsh_design::{
    ButtonSize, ButtonVariant, button, dialog, dialog_body, dialog_footer, dialog_header,
    dialog_title, dropdown_menu, dropdown_menu_item,
};

fn problem(p: Problem) -> &'static str {
    l(match p {
        Problem::Missing => "Install the pinned CLI for this device.",
        Problem::Install => "Installation failed. Check Node.js, npm and the connection.",
        Problem::Storage => "Check system key store access and try again.",
        Problem::Admin => "Organization approval is required.",
        Problem::Changed => "The account changed. Check the connection again.",
        Problem::Timeout => "The request expired. Try again.",
        Problem::Conflict => "Another MCP server already uses the name notion.",
        Problem::Auth => "Authorization failed. Check the account and try again.",
        Problem::Save => "Save unconfirmed. Check the destination before retrying.",
        Problem::Invalid => "The service returned an invalid response.",
        Problem::Cli | Problem::Setup => "The connector could not complete the request.",
    })
}
fn hint(p: Provider) -> &'static str {
    l(match p {
        Provider::Notion => {
            "Authorize Notion tools, then choose which bots can use them in Abilities."
        }
        Provider::Feishu => "Save replies to Feishu Docs with a separate lark-cli profile.",
        Provider::DingTalk => {
            "Save replies to DingTalk Docs. Robot delivery is managed separately."
        }
        Provider::Google => "Only files created or opened with this app.",
        Provider::OneDrive => "Access only the Boki folder in OneDrive.",
        Provider::Outlook => "Read and edit mail, and read calendars. No mail sending.",
    })
}
fn control(
    store: BokiStore,
    p: Provider,
    id: &'static str,
    label: &'static str,
    op: fn() -> Action,
) -> impl IntoElement {
    action_button(
        id,
        l(label),
        ButtonVariant::Outline,
        ButtonSize::Sm,
        None,
        move || {
            store.read(|s| {
                s.maintenance_lock.blocks_mutations()
                    || (id != "connector-cancel" && s.connections.values().any(State::busy))
            })
        },
        move || store.connection(p, op()),
    )
}
pub fn services(store: BokiStore) -> impl IntoElement {
    let states = computed(move || store.read(|s| s.connections.clone()));
    view()
        .test_id("connector-services")
        .gap_3()
        .children(Provider::all().map(move |p| {
            let state = computed(move || states.with(|s| s.get(&p).cloned().unwrap_or_default()));
            view()
                .gap_2()
                .child(body_text(l(p.title())))
                .child(caption_text(hint(p)))
                .child(dynamic(move || {
                    let current = state.get();
                    let mut content = view().gap_2();
                    let mut row = view().flex_row().items_center().gap_2().flex_wrap();
                    match current {
                        State::SigningIn => {
                            row = row
                                .child(loading_spinner("connector-signing-in", l("Connecting")))
                                .child(control(store, p, "connector-cancel", "Cancel", || {
                                    Action::Cancel
                                }));
                        }
                        State::Busy => {
                            row = row.child(loading_spinner("connector-loading", l("Working")));
                        }
                        State::Challenge(url) => {
                            if p.device_code() {
                                content = content.child(super::qr(
                                    "connector-qr",
                                    l("Scan to sign in"),
                                    &url,
                                    3,
                                ));
                            } else {
                                content = content.child(caption_text(l(
                                    "Copy the link and authorize in a browser on this computer.",
                                )));
                            }
                            if let Ok(uri) = url::Url::parse(&url)
                                && let Some(domain) = uri.host_str()
                            {
                                content = content.child(mono_text(domain.to_owned()));
                            }
                            row = row
                                .child(
                                    nsh_design::copy_button()
                                        .test_id("connector-copy")
                                        .value(url)
                                        .label(l("Copy sign-in URL")),
                                )
                                .child(control(store, p, "connector-cancel", "Cancel", || {
                                    Action::Cancel
                                }));
                        }
                        State::Connected { account, .. } => {
                            row = row
                                .child(body_text(format!("{} · {}", l("Connected"), account)))
                                .child(control(
                                    store,
                                    p,
                                    "connector-disconnect",
                                    "Disconnect",
                                    || Action::Logout,
                                ))
                                .child(control(store, p, "connector-refresh", "Refresh", || {
                                    Action::Check
                                }));
                        }
                        State::Failed(Problem::Missing | Problem::Install) if p.device_code() => {
                            let version = if p == Provider::Feishu {
                                "@larksuite/cli 1.0.101"
                            } else {
                                "dingtalk-workspace-cli 1.0.72"
                            };
                            content = content.child(caption_text(format!(
                                "{} · {version}",
                                problem(if current == State::Failed(Problem::Missing) {
                                    Problem::Missing
                                } else {
                                    Problem::Install
                                })
                            )));
                            row = row
                                .child(control(
                                    store,
                                    p,
                                    "connector-install",
                                    "Install CLI",
                                    || Action::Install,
                                ))
                                .child(control(store, p, "connector-refresh", "Refresh", || {
                                    Action::Check
                                }));
                        }
                        _ => {
                            if let State::Failed(reason) = current {
                                content = content.child(caption_text(problem(reason)))
                            }
                            if current == State::Expired {
                                content = content.child(caption_text(l("Needs re-auth")))
                            }
                            row = row
                                .child(control(store, p, "connector-connect", "Connect", || {
                                    Action::Login
                                }))
                                .child(control(
                                    store,
                                    p,
                                    "connector-refresh",
                                    "Check connection",
                                    || Action::Check,
                                ));
                            if matches!(
                                current,
                                State::Expired
                                    | State::Failed(
                                        Problem::Auth
                                            | Problem::Storage
                                            | Problem::Save
                                            | Problem::Changed
                                    )
                            ) {
                                row = row.child(control(
                                    store,
                                    p,
                                    "connector-disconnect",
                                    "Disconnect",
                                    || Action::Logout,
                                ))
                            }
                        }
                    }
                    content.child(row)
                }))
        }))
}

pub fn export(store: BokiStore, body: SharedString) -> impl IntoElement {
    let destination = signal(None::<Provider>);
    let name = signal(SharedString::default());
    let choices = computed(move || {
        store.read(|s| {
            s.connections
                .iter()
                .filter(|(p, s)| p.documents() && matches!(s, State::Connected { .. }))
                .map(|(p, _)| *p)
                .collect::<Vec<_>>()
        })
    });
    view()
        .child(dynamic(move || {
            if choices.with(Vec::is_empty) {
                return view().into_element();
            }
            let mut menu = dropdown_menu().trigger(
                button()
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .child(l("Save to…")),
            );
            for p in choices.get() {
                menu = menu.child(
                    dropdown_menu_item()
                        .label(l(p.title()))
                        .on_select(move |_: &()| destination.set(Some(p))),
                );
            }
            menu.into_element()
        }))
        .child(dynamic(move || {
            let Some(p) = destination.get() else {
                return view().into_element();
            };
            let body = body.clone();
            dialog()
                .open(true)
                .dialog_test_id("save-document-dialog")
                .on_open_change(move |visible: &bool| {
                    if !visible {
                        destination.set(None)
                    }
                })
                .child(dialog_header().child(dialog_title().child(format!(
                    "{} · {}",
                    l("Save reply"),
                    l(p.title())
                ))))
                .child(dialog_body().child(field_group_input(
                    "export-title",
                    l("Title"),
                    l("Document title"),
                    None,
                    true,
                    move || Some(name.get()),
                    false,
                    move |v: &SharedString| name.set(v.clone()),
                )))
                .child(
                    dialog_footer()
                        .child(action_button(
                            "export-cancel",
                            l("Cancel"),
                            ButtonVariant::Outline,
                            ButtonSize::Sm,
                            None,
                            false,
                            move || destination.set(None),
                        ))
                        .child(action_button(
                            "export-save",
                            l("Create document"),
                            ButtonVariant::Default,
                            ButtonSize::Sm,
                            None,
                            move || {
                                name.get().trim().is_empty()
                                    || store.read(|s| {
                                        s.maintenance_lock.blocks_mutations()
                                            || s.connections.values().any(State::busy)
                                    })
                            },
                            move || {
                                store.connection(
                                    p,
                                    Action::Save {
                                        title: name.get_untracked().trim().to_owned(),
                                        body: body.to_string(),
                                    },
                                );
                                destination.set(None);
                                name.set(SharedString::default());
                            },
                        )),
                )
                .into_element()
        }))
}
