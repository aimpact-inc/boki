//! Settings: accounts, models, skills, plugins, tools, about. Each page is a list and one
//! button that adds to it.

use nsh_core::prelude::*;
use nsh_design::{BadgeVariant, spinner};

use super::abilities::{bots_pick, lost_tools};
use crate::corgi::{CORGI_DISPLAY_PT, Scene, corgi_portrait, pet_boki};
use crate::store::{
    AccountLoginUiState, AccountRecord, AgentAccess, AgentState, BokiStore, DesktopTab, LocalAgent,
    MaintenanceLockState, McpServerRecord, PluginRecord, ProviderKeyState, ProviderRecord,
    SkillRecord,
};
use crate::trf;
use crate::ui::{
    MenuAction, Pick, badge_text, caption, choice_input, confirm, copy_btn, empty, folder_input,
    form_dialog, form_field, heading, icon_tile, label_strong, may_open, notice, open_link, page,
    panel, pick_btn, primary_btn, quiet_btn, row, row_menu, row_text, rows, say, say_each,
    secret_input, section_with, service_name, text_input, tr,
};

/// The settings page of `tab`.
pub fn settings_page(store: BokiStore, tab: DesktopTab) -> AnyElement {
    match tab {
        DesktopTab::Accounts => accounts_page(store).into_element(),
        DesktopTab::Providers => providers_page(store).into_element(),
        DesktopTab::Skills => skills_page(store).into_element(),
        DesktopTab::Plugins => plugins_page(store).into_element(),
        DesktopTab::Mcp => tools_page(store).into_element(),
        DesktopTab::Updates | DesktopTab::Device => about_page(store).into_element(),
        // The window draws the others itself.
        _ => view().into_element(),
    }
}

/// The last thing that went wrong, over a page's list.
pub(super) fn trouble(store: BokiStore) -> impl IntoElement {
    when(
        move || store.read(|s| s.last_notice.is_some()),
        move || {
            notice(
                "desktop-workbench-notice",
                "triangle-alert",
                true,
                move || store.read(|s| s.last_notice.as_deref().map(say).unwrap_or_default()),
                quiet_btn(
                    "desktop-notice-dismiss",
                    move || tr("action.dismiss"),
                    false,
                    move || store.set_notice(None),
                ),
            )
        },
    )
}

/// `rows` of `items`, or `none` while there are no items.
pub(super) fn list_or_empty<T: Clone + PartialEq + 'static, E: IntoElement, N: IntoElement>(
    items: Memo<Vec<T>>,
    item: impl Fn(T) -> E + Copy + 'static,
    none: impl Fn() -> N + 'static,
) -> impl IntoElement {
    dynamic(move || {
        let items = items.get();
        if items.is_empty() {
            untracked(|| none().into_element())
        } else {
            untracked(move || rows().children(items.into_iter().map(item)).into_element())
        }
    })
}

/// The part of an address people recognize.
fn host_of(url: &str) -> SharedString {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    SharedString::from(rest.split('/').next().unwrap_or(rest).to_owned())
}

fn blank(value: Signal<SharedString>) -> bool {
    value.with(|v| v.trim().is_empty())
}

pub(super) fn clear(values: &[Signal<SharedString>]) {
    for value in values {
        value.set(SharedString::default());
    }
}

// Accounts

/// A service's own sign-in on this computer, outside Boki.
const DEFAULT_ACCOUNT: &str = "default";

fn accounts_page(store: BokiStore) -> impl IntoElement {
    let services = computed(move || store.read(|s| s.supported_account_runtimes.clone()));
    // The computer itself is listed by the Host; it is not an account anyone signs in to.
    let accounts = computed(move || {
        store.read(|s| {
            s.accounts
                .iter()
                .filter(|a| a.supports_login || !a.is_default)
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let held = computed(move || {
        store.read(|s| {
            matches!(s.account_login, AccountLoginUiState::Running { .. })
                || s.maintenance_lock.blocks_mutations()
        })
    });
    let adding = signal(false);
    let service = signal(SharedString::default());
    let name = signal(SharedString::default());
    let renaming = signal(None::<(SharedString, SharedString)>);
    let rename_open = signal(false);
    let new_name = signal(SharedString::default());

    let open_add = move || {
        clear(&[name]);
        service.set(services.with_untracked(|s| s.first().cloned().unwrap_or_default()));
        adding.set(true);
    };
    let add_button = move || {
        when(
            move || services.with(|s| !s.is_empty()),
            move || {
                primary_btn(
                    "desktop-account-add-btn",
                    move || tr("accounts.add"),
                    held,
                    open_add,
                )
            },
        )
    };
    page(
        "desktop-accounts-panel",
        "nav.accounts",
        when(move || accounts.with(|a| !a.is_empty()), add_button),
        view()
            .app_class("gap-4")
            .child(trouble(store))
            .child(login_panel(store))
            .child(list_or_empty(
                accounts,
                move |account| {
                    account_row(store, held, account, move |account| {
                        renaming.set(Some((account.runtime.clone(), account.id.clone())));
                        new_name.set(account.display_name.clone());
                        rename_open.set(true);
                    })
                },
                move || {
                    dynamic(move || {
                        let key = if services.with(Vec::is_empty) {
                            "accounts.noKinds"
                        } else {
                            "accounts.empty"
                        };
                        untracked(|| empty("user-round", key, add_button()).into_element())
                    })
                },
            ))
            .child(form_dialog(
                "desktop-account-add-dialog",
                "accounts.add",
                adding,
                ("desktop-account-start-login-btn", "accounts.signIn"),
                move || held.get() || blank(service),
                move || {
                    let label = name.get_untracked();
                    let label = label.trim();
                    store.start_account_login(
                        &service.get_untracked(),
                        None,
                        (!label.is_empty()).then_some(label),
                    );
                },
                view()
                    .app_class("gap-4")
                    .child(dynamic(move || {
                        let options = services
                            .get()
                            .into_iter()
                            .map(|s| (s.clone(), service_name(&s)))
                            .collect();
                        untracked(|| {
                            form_field(
                                "accounts.service",
                                choice_input(
                                    "desktop-account-service",
                                    "accounts.service",
                                    options,
                                    service,
                                ),
                            )
                            .into_element()
                        })
                    }))
                    .child(form_field(
                        "accounts.name",
                        text_input(
                            "desktop-account-new-label-input",
                            "accounts.name",
                            "",
                            false,
                            name,
                        ),
                    )),
            ))
            .child(form_dialog(
                "desktop-account-rename-dialog",
                "accounts.renameTitle",
                rename_open,
                ("desktop-account-rename-btn", "action.save"),
                move || blank(new_name),
                move || {
                    if let Some((runtime, id)) = renaming.get_untracked() {
                        store.rename_account(&runtime, &id, &new_name.get_untracked());
                    }
                },
                form_field(
                    "accounts.name",
                    text_input(
                        "desktop-account-rename-input",
                        "accounts.name",
                        "",
                        false,
                        new_name,
                    ),
                ),
            )),
    )
}

fn account_row(
    store: BokiStore,
    held: Memo<bool>,
    account: AccountRecord,
    rename: impl Fn(&AccountRecord) + 'static,
) -> impl IntoElement {
    let title = if account.is_default {
        service_name(&account.runtime)
    } else {
        account.display_name.clone()
    };
    let identity = account
        .host_state
        .strip_prefix(account.runtime.as_ref())
        .and_then(|rest| rest.strip_prefix(" · "))
        .unwrap_or_default()
        .to_owned();
    let (is_default, runtime, usage) = (
        account.is_default,
        account.runtime.clone(),
        account.quota_summary.clone(),
    );
    let detail = move || {
        let who = if is_default && account.verification_required {
            tr("accounts.default")
        } else if is_default {
            store.read(|s| {
                if s.looking_for_agents {
                    return tr("agents.scanning");
                }
                s.agents
                    .iter()
                    .find(|a| a.id == runtime.as_ref())
                    .map_or_else(|| tr("accounts.default"), |a| tr(agent_label(a)))
            })
        } else {
            SharedString::from(format!("{} · {identity}", service_name(&runtime)))
        };
        match &usage {
            Some(usage) => SharedString::from(format!("{who}\n{}", say_each(usage))),
            None => who,
        }
    };

    let sign_in = {
        let (runtime, id) = (account.runtime.clone(), account.id.clone());
        move || {
            let id = if is_default { DEFAULT_ACCOUNT } else { &id };
            store.start_account_login(&runtime, Some(id), None);
        }
    };
    let sign_in_id = if is_default {
        "desktop-account-default-login-btn"
    } else {
        "desktop-account-reauth-btn"
    };
    let mut actions = Vec::new();
    if account.supports_quota_probe {
        let (runtime, id) = (account.runtime.clone(), account.id.clone());
        actions.push(MenuAction::new(
            if is_default {
                "desktop-account-default-quota-btn"
            } else {
                "desktop-account-quota-btn"
            },
            "accounts.usage",
            "gauge",
            move || {
                store.refresh_account_quota(&runtime, (!is_default).then_some(id.as_ref()));
            },
        ));
    }
    if !is_default {
        let record = account.clone();
        actions.push(MenuAction::new(
            "desktop-account-rename-menu",
            "accounts.rename",
            "pencil",
            move || rename(&record),
        ));
        let (runtime, id, paused) = (account.runtime.clone(), account.id.clone(), account.paused);
        actions.push(MenuAction::new(
            "desktop-account-pause-btn",
            if paused {
                "accounts.resume"
            } else {
                "accounts.pause"
            },
            if paused { "play" } else { "pause" },
            move || store.set_account_paused(&runtime, &id, !paused),
        ));
    }
    let needs_sign_in = account.verification_required && account.supports_login;
    if account.supports_login && !needs_sign_in {
        actions.push(
            MenuAction::new(
                sign_in_id,
                "accounts.signInNeeded",
                "log-in",
                sign_in.clone(),
            )
            .disabled(move || held.get()),
        );
    }
    if !is_default {
        let (runtime, id, name) = (account.runtime.clone(), account.id.clone(), title.clone());
        actions.push(
            MenuAction::new(
                "desktop-account-delete-btn",
                "action.remove",
                "trash-2",
                move || {
                    let (runtime, id) = (runtime.clone(), id.clone());
                    confirm(
                        trf!("accounts.removeAsk", name = name),
                        Some(tr("accounts.removeNote")),
                        tr("action.remove"),
                        move || store.delete_account(&runtime, &id),
                    );
                },
            )
            .destructive(),
        );
    }
    let menu_title = title.clone();
    row()
        .test_id("desktop-account-card")
        .child(icon_tile("user-round"))
        .child(row_text(title, detail))
        .when(account.paused, |el| {
            el.child(badge_text(
                "desktop-account-status",
                BadgeVariant::Secondary,
                move || tr("accounts.paused"),
            ))
        })
        .when(needs_sign_in, |el| {
            el.child(quiet_btn(
                sign_in_id,
                move || tr("accounts.signInNeeded"),
                held,
                sign_in,
            ))
        })
        .child(row_menu(
            "desktop-account-menu",
            move || SharedString::from(format!("{} {menu_title}", tr("action.more"))),
            actions,
        ))
}

/// The sign-in that runs now, and how it ended.
fn login_panel(store: BokiStore) -> impl IntoElement {
    let state = computed(move || store.read(|s| s.account_login.clone()));
    let code = signal(SharedString::default());
    let close = move || {
        clear(&[code]);
        store.cancel_account_login();
    };
    dynamic(move || {
        let state = state.get();
        untracked(move || match state {
            AccountLoginUiState::Idle => view().into_element(),
            AccountLoginUiState::Completed { summary, .. } => notice(
                "desktop-account-login-completed",
                "circle-check",
                false,
                move || say(&summary),
                quiet_btn(
                    "desktop-account-login-dismiss-btn",
                    move || tr("action.dismiss"),
                    false,
                    close,
                ),
            )
            .into_element(),
            AccountLoginUiState::Failed { message, .. } => notice(
                "desktop-account-login-failed",
                "triangle-alert",
                true,
                move || SharedString::from(format!("{}: {}", tr("login.failed"), say(&message))),
                quiet_btn(
                    "desktop-account-login-dismiss-btn",
                    move || tr("action.dismiss"),
                    false,
                    close,
                ),
            )
            .into_element(),
            AccountLoginUiState::Running {
                runtime,
                url,
                user_code,
                code_submitted,
                ..
            } => {
                let service = service_name(&runtime);
                let opened = url.is_some();
                let host = url.as_deref().map(host_of);
                let busy = code_submitted || !opened;
                panel("desktop-account-login-active-card")
                    .child(
                        view()
                            .app_class("flex-row items-center gap-3")
                            .child(
                                view()
                                    .app_class("min-w-0 flex-1 gap-0.5")
                                    .child(label_strong(move || {
                                        trf!("login.title", service = service)
                                    }))
                                    .child(caption(move || match &host {
                                        _ if code_submitted => tr("login.checking"),
                                        Some(host) => host.clone(),
                                        None => tr("login.preparing"),
                                    })),
                            )
                            .when(busy, |el| {
                                el.child(
                                    view()
                                        .test_id("desktop-account-login-spinner")
                                        .child(spinner()),
                                )
                            }),
                    )
                    .when_some(user_code.filter(|_| !code_submitted), |el, user_code| {
                        let copied = user_code.clone();
                        el.child(
                            view()
                                .app_class("gap-2")
                                .child(caption(move || tr("login.enterCode")))
                                .child(
                                    view()
                                        .app_class("flex-row items-center gap-3")
                                        .child(text(user_code).selectable(true).app_class(
                                            "font-mono text-2xl font-semibold text-foreground",
                                        ))
                                        .child(copy_btn(
                                            "desktop-account-login-copy-code-btn",
                                            "login.copyCode",
                                            move || Some(copied.clone()),
                                        )),
                                ),
                        )
                    })
                    .when(opened && !code_submitted, |el| {
                        el.child(
                            view()
                                .app_class("flex-row items-end gap-2")
                                .child(view().app_class("min-w-0 flex-1").child(form_field(
                                    "login.pasteCode",
                                    secret_input(
                                        "desktop-account-login-code-input",
                                        "login.pasteCode",
                                        code,
                                    ),
                                )))
                                .child(quiet_btn(
                                    "desktop-account-login-submit-code-btn",
                                    move || tr("login.submit"),
                                    move || blank(code),
                                    move || {
                                        let value = code.get_untracked();
                                        clear(&[code]);
                                        store.submit_account_login_code(&value);
                                    },
                                )),
                        )
                    })
                    .child(
                        view()
                            .app_class("flex-row flex-wrap items-center justify-end gap-2")
                            .child(quiet_btn(
                                "desktop-account-login-cancel-btn",
                                move || tr("action.cancel"),
                                false,
                                close,
                            ))
                            .when_some(url.filter(|_| !code_submitted), |el, url| {
                                let copied = url.clone();
                                el.child(copy_btn(
                                    "desktop-account-login-copy-url-btn",
                                    "login.copyLink",
                                    move || Some(copied.clone()),
                                ))
                                .when(may_open(&url), |el| {
                                    el.child(open_link(
                                        "desktop-account-login-open-btn",
                                        "login.open",
                                        url,
                                    ))
                                })
                            }),
                    )
                    .into_element()
            }
        })
    })
}

// Models

fn providers_page(store: BokiStore) -> impl IntoElement {
    store.look_for_agents();
    let providers = computed(move || store.read(|s| s.providers.clone()));
    let agents = computed(move || store.read(|s| s.agents.clone()));
    let has_local =
        computed(move || agents.with(|rows| rows.iter().any(LocalAgent::works_unchosen)));
    let adding = signal(false);
    let name = signal(SharedString::default());
    let protocol = signal(SharedString::from("openai-chat"));
    let url = signal(SharedString::default());
    let model = signal(SharedString::default());
    let limit = signal(SharedString::default());
    let key = signal(SharedString::default());
    let add_button = move || {
        primary_btn(
            "desktop-provider-add-btn",
            move || tr("providers.add"),
            false,
            move || {
                clear(&[name, url, model, limit, key]);
                adding.set(true);
            },
        )
    };
    page(
        "desktop-providers-panel",
        "nav.providers",
        when(
            move || has_local.get() || providers.with(|p| !p.is_empty()),
            add_button,
        ),
        view()
            .app_class("gap-4")
            .child(trouble(store))
            .child(section_with(
                "agents.title",
                quiet_btn(
                    "agents-refresh",
                    || tr("agents.refresh"),
                    move || store.read(|s| s.looking_for_agents),
                    move || store.look_for_agents(),
                ),
                dynamic(move || {
                    let agents = agents.get();
                    if agents.is_empty() {
                        let key = if store.read(|s| s.looking_for_agents) {
                            "agents.scanning"
                        } else {
                            "agents.empty"
                        };
                        return caption(move || tr(key)).into_element();
                    }
                    untracked(move || {
                        rows()
                            .children(agents.into_iter().map(|a| agent_row(store, a)))
                            .into_element()
                    })
                }),
            ))
            .child(list_or_empty(
                providers,
                move |provider| provider_row(store, provider),
                move || {
                    when(
                        move || !has_local.get(),
                        move || empty("cpu", "providers.empty", add_button()),
                    )
                },
            ))
            .child(form_dialog(
                "desktop-provider-dialog",
                "providers.add",
                adding,
                ("desktop-provider-save-btn", "action.save"),
                move || blank(name) || blank(url) || blank(model),
                move || {
                    // The key leaves the form before anything else can read it.
                    let secret = key.get_untracked();
                    clear(&[key]);
                    store.save_provider(
                        &name.get_untracked(),
                        &protocol.get_untracked(),
                        &url.get_untracked(),
                        &model.get_untracked(),
                        &secret,
                        &limit.get_untracked(),
                    );
                },
                view()
                    .app_class("gap-4")
                    .child(form_field(
                        "providers.name",
                        text_input(
                            "desktop-provider-name-input",
                            "providers.name",
                            "work",
                            true,
                            name,
                        ),
                    ))
                    .child(form_field(
                        "providers.kind",
                        choice_input(
                            "desktop-provider-protocol",
                            "providers.kind",
                            [
                                ("openai-chat", "OpenAI Chat"),
                                ("openai-responses", "OpenAI Responses"),
                                ("anthropic-messages", "Anthropic"),
                                ("google-generative-ai", "Google AI"),
                            ]
                            .map(|(id, label)| (id.into(), label.into()))
                            .to_vec(),
                            protocol,
                        ),
                    ))
                    .child(form_field(
                        "providers.url",
                        text_input(
                            "desktop-provider-url-input",
                            "providers.url",
                            "https://",
                            true,
                            url,
                        ),
                    ))
                    .child(form_field(
                        "providers.model",
                        text_input(
                            "desktop-provider-model-input",
                            "providers.model",
                            "",
                            true,
                            model,
                        ),
                    ))
                    .child(form_field(
                        "providers.limit",
                        text_input(
                            "desktop-provider-limit-input",
                            "providers.limit",
                            "256–32768",
                            true,
                            limit,
                        ),
                    ))
                    .child(form_field(
                        "providers.key",
                        secret_input("desktop-provider-key-input", "providers.key", key),
                    )),
            )),
    )
}

fn agent_label(agent: &LocalAgent) -> &'static str {
    match agent.state {
        AgentState::DetectedOnly => "agents.detected",
        AgentState::Unknown => "agents.unknown",
        AgentState::NonSubscription => "agents.nonSubscription",
        AgentState::Ready if agent.subscribed => "agents.subscription",
        AgentState::Ready if agent.never_asks => "agents.neverAsks",
        AgentState::Ready => "agents.ownRules",
        AgentState::SignedOut => "agents.signedOut",
        AgentState::TooOld => "agents.tooOld",
        AgentState::Broken => "agents.broken",
    }
}

fn agent_row(store: BokiStore, agent: LocalAgent) -> impl IntoElement {
    let name = service_name(&agent.id);
    let label = agent_label(&agent);
    let version = agent.version.unwrap_or_default();
    let (state, never_asks, current) = (agent.state, agent.never_asks, agent.access);
    let choose = !agent.can_only_read && state == AgentState::Ready;
    let id = agent.id;
    let access_label = |access| {
        tr(match access {
            AgentAccess::Off => "agents.off",
            AgentAccess::Tasks => "agents.tasks",
            AgentAccess::MainAndTasks => "agents.main",
        })
    };
    let levels = [
        AgentAccess::Off,
        AgentAccess::Tasks,
        AgentAccess::MainAndTasks,
    ];
    let picks = levels
        .into_iter()
        .map(|access| {
            let id = id.clone();
            let name = name.clone();
            Pick::choice(access_label(access), access == current, move || {
                if access == current {
                    return;
                }
                let id = id.clone();
                let apply = move || store.set_agent_access(&id, access);
                let (ask, note) = match access {
                    AgentAccess::Off => return apply(),
                    AgentAccess::Tasks if !never_asks || current == AgentAccess::MainAndTasks => {
                        return apply();
                    }
                    AgentAccess::Tasks => {
                        (trf!("agents.allowAsk", name = name), tr("agents.allowNote"))
                    }
                    AgentAccess::MainAndTasks => (
                        trf!("agents.mainAsk", name = name),
                        tr(if never_asks {
                            "agents.mainUnattended"
                        } else {
                            "agents.mainOwnRules"
                        }),
                    ),
                };
                confirm(ask, Some(note), tr("agents.allowDo"), apply);
            })
        })
        .collect();
    row()
        .test_id("desktop-agent-row")
        .child(icon_tile("square-terminal"))
        .child(row_text(name, version))
        .child(badge_text(
            "desktop-agent-state",
            if matches!(state, AgentState::Ready | AgentState::DetectedOnly) {
                BadgeVariant::Secondary
            } else {
                BadgeVariant::Warning
            },
            move || tr(label),
        ))
        .when(choose, |el| {
            el.child(pick_btn(
                "desktop-agent-allow",
                false,
                access_label(current),
                picks,
            ))
        })
}

fn provider_row(store: BokiStore, provider: ProviderRecord) -> impl IntoElement {
    let name = provider.name.clone();
    let state = provider.key_state;
    let service = SharedString::from(format!(
        "{} · {}",
        provider.model,
        host_of(&provider.base_url)
    ));
    row()
        .test_id("desktop-provider-card")
        .child(icon_tile("cpu"))
        .child(row_text(provider.name.clone(), move || {
            match provider.answer_limit {
                Some(limit) => trf!("providers.limited", service = service, limit = limit),
                None => service.clone(),
            }
        }))
        .child(match state {
            ProviderKeyState::Missing => badge_text(
                "desktop-provider-key-state",
                BadgeVariant::Warning,
                move || tr("providers.keyMissing"),
            )
            .into_element(),
            ProviderKeyState::Stored | ProviderKeyState::NotNeeded => view()
                .test_id("desktop-provider-key-state")
                .child(caption(move || {
                    tr(if state == ProviderKeyState::Stored {
                        "providers.keySaved"
                    } else {
                        "providers.keyNone"
                    })
                }))
                .into_element(),
        })
        .child(remove_menu(
            "desktop-provider-menu",
            "desktop-provider-remove-btn",
            "action.remove",
            provider.name,
            "providers.removeAsk",
            Some("providers.removeNote"),
            move || store.remove_provider(&name),
        ))
}

/// The ⋯ menu of a row that can only be taken away.
fn remove_menu(
    test_id: &'static str,
    item_test_id: &'static str,
    action: &'static str,
    name: SharedString,
    ask: &'static str,
    note: Option<&'static str>,
    on_remove: impl Fn() + Clone + 'static,
) -> impl IntoElement {
    let title = name.clone();
    row_menu(
        test_id,
        move || SharedString::from(format!("{} {title}", tr("action.more"))),
        vec![
            MenuAction::new(item_test_id, action, "trash-2", move || {
                confirm(
                    trf!(ask, name = name),
                    note.map(tr),
                    tr(action),
                    on_remove.clone(),
                );
            })
            .destructive(),
        ],
    )
}

// Skills

fn skills_page(store: BokiStore) -> impl IntoElement {
    let skills = computed(move || store.read(|s| s.skills.clone()));
    let adding = signal(false);
    let id = signal(SharedString::default());
    let path = signal(SharedString::default());
    let add_button = move || {
        primary_btn(
            "desktop-skill-add-btn",
            move || tr("skills.add"),
            false,
            move || {
                clear(&[id, path]);
                adding.set(true);
            },
        )
    };
    page(
        "desktop-skills-panel",
        "nav.skills",
        when(move || skills.with(|s| !s.is_empty()), add_button),
        view()
            .app_class("gap-4")
            .child(trouble(store))
            .child(list_or_empty(
                skills,
                move |skill| skill_row(store, skill),
                move || empty("sparkles", "skills.empty", add_button()),
            ))
            .child(form_dialog(
                "desktop-skill-dialog",
                "skills.add",
                adding,
                ("desktop-skill-pin-btn", "action.add"),
                move || blank(id) || blank(path),
                move || store.pin_skill(&id.get_untracked(), &path.get_untracked()),
                view()
                    .app_class("gap-4")
                    .child(form_field(
                        "skills.folder",
                        folder_input(
                            "desktop-skill-path-input",
                            "desktop-skill-choose-btn",
                            "skills.folder",
                            path,
                        ),
                    ))
                    .child(form_field(
                        "skills.name",
                        text_input(
                            "desktop-skill-id-input",
                            "skills.name",
                            "daily-summary",
                            true,
                            id,
                        ),
                    )),
            )),
    )
}

fn skill_row(store: BokiStore, skill: SkillRecord) -> impl IntoElement {
    let id = skill.id;
    row()
        .test_id("desktop-skill-card")
        .child(icon_tile("sparkles"))
        .child(row_text(skill.name.clone(), skill.description))
        .child(remove_menu(
            "desktop-skill-menu",
            "desktop-skill-remove-btn",
            "action.remove",
            skill.name,
            "skills.removeAsk",
            None,
            move || store.remove_skill(&id),
        ))
}

// Plugins

fn plugins_page(store: BokiStore) -> impl IntoElement {
    let plugins = computed(move || store.read(|s| s.plugins.clone()));
    let adding = signal(false);
    let path = signal(SharedString::default());
    let add_button = move || {
        primary_btn(
            "desktop-plugin-add-btn",
            move || tr("plugins.add"),
            false,
            move || {
                clear(&[path]);
                adding.set(true);
            },
        )
    };
    page(
        "desktop-plugins-panel",
        "nav.plugins",
        when(move || plugins.with(|p| !p.is_empty()), add_button),
        view()
            .app_class("gap-4")
            .child(trouble(store))
            .child(list_or_empty(
                plugins,
                move |plugin| plugin_row(store, plugin),
                move || empty("blocks", "plugins.empty", add_button()),
            ))
            .child(form_dialog(
                "desktop-plugin-dialog",
                "plugins.add",
                adding,
                ("desktop-plugin-install-btn", "action.add"),
                move || blank(path),
                move || store.install_plugin(&path.get_untracked()),
                form_field(
                    "plugins.folder",
                    folder_input(
                        "desktop-plugin-path-input",
                        "desktop-plugin-choose-btn",
                        "plugins.folder",
                        path,
                    ),
                ),
            )),
    )
}

fn plugin_row(store: BokiStore, plugin: PluginRecord) -> impl IntoElement {
    let name = plugin.name.clone();
    let (version, skills, connections) = (plugin.version, plugin.skill_count, plugin.mcp_count);
    let problems = plugin.diagnostics.join("\n");
    row()
        .test_id("desktop-plugin-card")
        .child(icon_tile("blocks"))
        .child(row_text(plugin.name.clone(), move || {
            let contents = trf!(
                "plugins.contents",
                version = version,
                skills = skills,
                connections = connections
            );
            if problems.is_empty() {
                contents
            } else {
                SharedString::from(format!("{contents}\n{problems}"))
            }
        }))
        .child(remove_menu(
            "desktop-plugin-menu",
            "desktop-plugin-remove-btn",
            "action.remove",
            plugin.name,
            "plugins.removeAsk",
            None,
            move || store.remove_plugin(&name),
        ))
}

// Connections

fn tools_page(store: BokiStore) -> impl IntoElement {
    let servers = computed(move || store.read(|s| s.mcp_servers.clone()));
    let allowed = computed(move || store.read(|s| s.mcp_allowlist.clone()));
    let adding = signal(false);
    let name = signal(SharedString::default());
    let url = signal(SharedString::default());
    let token = signal(SharedString::default());
    let allowing = signal(false);
    let server = signal(SharedString::default());
    let tool = signal(SharedString::default());
    let has_servers = computed(move || servers.with(|s| !s.is_empty()));
    let add_button = move || {
        primary_btn(
            "desktop-mcp-new-btn",
            move || tr("mcp.add"),
            false,
            move || {
                clear(&[name, url, token]);
                adding.set(true);
            },
        )
    };
    let server_name = move |url: &str| {
        servers.with(|s| {
            s.iter()
                .find(|s| s.url == *url)
                .map_or_else(|| host_of(url), |s| s.name.clone())
        })
    };
    page(
        "desktop-mcp-panel",
        "nav.mcp",
        when(move || has_servers.get(), add_button),
        view()
            .app_class("gap-8")
            .child(trouble(store))
            .child(list_or_empty(
                servers,
                move |record| server_row(store, record),
                move || empty("plug", "mcp.empty", add_button()),
            ))
            .child(lost_tools(store))
            .child(when(
                move || has_servers.get() || allowed.with(|a| !a.is_empty()),
                move || {
                    section_with(
                        "mcp.allowed",
                        when(
                            move || has_servers.get(),
                            move || {
                                quiet_btn(
                                    "desktop-mcp-allow-open-btn",
                                    move || tr("mcp.allow"),
                                    false,
                                    move || {
                                        clear(&[tool]);
                                        server.set(servers.with_untracked(|s| {
                                            s.first().map(|s| s.url.clone()).unwrap_or_default()
                                        }));
                                        allowing.set(true);
                                    },
                                )
                            },
                        ),
                        view()
                            .test_id("desktop-mcp-allowlist-card")
                            .child(list_or_empty(
                                allowed,
                                move |entry| {
                                    let (url, tool) =
                                        (entry.server_url.clone(), entry.tool_name.clone());
                                    row()
                                        .test_id("desktop-mcp-allowlist-entry")
                                        .child(row_text(entry.tool_name, move || {
                                            server_name(&entry.server_url)
                                        }))
                                        .child(quiet_btn(
                                            "desktop-mcp-revoke-btn",
                                            move || tr("mcp.revoke"),
                                            false,
                                            move || store.revoke_mcp_tool(&url, &tool),
                                        ))
                                },
                                || caption(move || tr("mcp.none")),
                            )),
                    )
                },
            ))
            .child(form_dialog(
                "desktop-mcp-dialog",
                "mcp.add",
                adding,
                ("desktop-mcp-add-btn", "action.add"),
                move || blank(name) || blank(url),
                move || {
                    let secret = token.get_untracked();
                    clear(&[token]);
                    store.add_remote_mcp(
                        &name.get_untracked(),
                        &url.get_untracked(),
                        (!secret.trim().is_empty()).then_some(secret.as_ref()),
                    );
                },
                view()
                    .app_class("gap-4")
                    .child(form_field(
                        "mcp.name",
                        text_input("desktop-mcp-name-input", "mcp.name", "docs", true, name),
                    ))
                    .child(form_field(
                        "mcp.url",
                        text_input("desktop-mcp-url-input", "mcp.url", "https://", true, url),
                    ))
                    .child(form_field(
                        "mcp.token",
                        secret_input("desktop-mcp-token-input", "mcp.token", token),
                    )),
            ))
            .child(form_dialog(
                "desktop-mcp-allow-dialog",
                "mcp.allow",
                allowing,
                ("desktop-mcp-allow-btn", "ask.always"),
                move || blank(tool) || blank(server),
                move || store.allow_mcp_tool(&server.get_untracked(), &tool.get_untracked()),
                view()
                    .app_class("gap-4")
                    .child(dynamic(move || {
                        let options = servers.get().into_iter().map(|s| (s.url, s.name)).collect();
                        untracked(|| {
                            form_field(
                                "mcp.server",
                                choice_input(
                                    "desktop-mcp-allow-server",
                                    "mcp.server",
                                    options,
                                    server,
                                ),
                            )
                            .into_element()
                        })
                    }))
                    .child(form_field(
                        "mcp.tool",
                        text_input(
                            "desktop-mcp-allow-tool-input",
                            "mcp.tool",
                            "search_docs",
                            true,
                            tool,
                        ),
                    )),
            )),
    )
}

fn server_row(store: BokiStore, server: McpServerRecord) -> impl IntoElement {
    let id = server.id.clone();
    row()
        .test_id("desktop-mcp-card")
        .child(icon_tile("plug"))
        .child(row_text(server.name.clone(), host_of(&server.url)))
        .child(bots_pick(store, server.id.clone(), server.url.clone()))
        .child(remove_menu(
            "desktop-mcp-menu",
            "desktop-mcp-remove-btn",
            "mcp.remove",
            server.name,
            "mcp.removeAsk",
            None,
            move || store.remove_remote_mcp(&id),
        ))
}

// About

fn about_page(store: BokiStore) -> impl IntoElement {
    let update = computed(move || store.read(|s| s.maintenance_lock.clone()));
    let state = move || {
        update.with(|u| match u {
            MaintenanceLockState::Unlocked => SharedString::default(),
            MaintenanceLockState::Checking => tr("about.checking"),
            MaintenanceLockState::Downloading { version } => {
                trf!("about.downloading", version = version)
            }
            MaintenanceLockState::Draining { .. } => tr("about.preparing"),
            MaintenanceLockState::ReadyForHandover { version } => {
                trf!("about.ready", version = version)
            }
            MaintenanceLockState::Installing => tr("about.installing"),
            MaintenanceLockState::Failed { message } => say(message),
        })
    };
    page(
        "desktop-updates-panel",
        "nav.updates",
        view(),
        view()
            .app_class("gap-8")
            .child(
                view()
                    .test_id("desktop-lock-card")
                    .app_class("flex-row items-center gap-4")
                    .child(dynamic(move || match update.get() {
                        MaintenanceLockState::Checking => {
                            Scene::Thinking.sticker(CORGI_DISPLAY_PT).into_element()
                        }
                        MaintenanceLockState::Unlocked => {
                            untracked(|| pet_boki(CORGI_DISPLAY_PT).into_element())
                        }
                        _ => corgi_portrait(CORGI_DISPLAY_PT).into_element(),
                    }))
                    .child(
                        view()
                            .app_class("min-w-0 flex-1 gap-0.5")
                            .child(heading("Boki"))
                            .child(caption(|| {
                                trf!("about.versionIs", version = crate::updates::VERSION)
                            }))
                            .child(when(move || !state().is_empty(), move || caption(state))),
                    )
                    .child(dynamic(move || {
                        let update = update.get();
                        untracked(move || update_buttons(store, &update).into_element())
                    })),
            )
            // What the last check found.
            .child(when(
                move || store.read(|s| s.last_notice.is_some()),
                move || {
                    notice(
                        "desktop-workbench-notice",
                        "info",
                        false,
                        move || {
                            store.read(|s| s.last_notice.as_deref().map(say).unwrap_or_default())
                        },
                        quiet_btn(
                            "desktop-notice-dismiss",
                            move || tr("action.dismiss"),
                            false,
                            move || store.set_notice(None),
                        ),
                    )
                },
            ))
            .child(
                rows().child(
                    row()
                        .child(row_text(
                            move || tr("about.help"),
                            move || tr("about.helpNote"),
                        ))
                        .child(copy_btn("device-copy-report", "action.copy", move || {
                            Some(diagnostics(store))
                        })),
                ),
            ),
    )
}

fn update_buttons(store: BokiStore, update: &MaintenanceLockState) -> impl IntoElement + use<> {
    let line = view().app_class("flex-row items-center gap-2");
    let later = move || {
        quiet_btn(
            "desktop-lock-unlock",
            move || tr("about.later"),
            false,
            move || store.set_maintenance_lock(MaintenanceLockState::Unlocked),
        )
    };
    match update {
        MaintenanceLockState::Checking
        | MaintenanceLockState::Downloading { .. }
        | MaintenanceLockState::Installing => line.child(spinner()),
        MaintenanceLockState::Draining { .. } => line.child(later()),
        MaintenanceLockState::ReadyForHandover { .. } => line.child(later()).child(primary_btn(
            "install-update",
            move || tr("about.install"),
            false,
            move || store.set_maintenance_lock(MaintenanceLockState::Installing),
        )),
        MaintenanceLockState::Unlocked | MaintenanceLockState::Failed { .. } => {
            line.child(crate::updates::configured().then(|| {
                quiet_btn(
                    "check-updates",
                    move || tr("about.check"),
                    false,
                    move || store.check_update(),
                )
                .into_element()
            }))
        }
    }
}

/// What helps to find a fault: the version, the system, and how many of each thing there are.
fn diagnostics(store: BokiStore) -> SharedString {
    store
        .read(|s| {
            serde_json::json!({
                "version": crate::updates::VERSION,
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "running": s.tray_ready,
                "threads": s.threads.len(),
                "agents": s.board.agents.len(),
                "providers": s.providers.len(),
                "plugins": s.plugins.len(),
                "skills": s.skills.len(),
                "mcp": s.mcp_servers.len(),
                "pending_approvals": s.pending_approvals.len(),
            })
        })
        .to_string()
        .into()
}
