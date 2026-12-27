//! Desktop workbench management views: Multi-Account (M4-13), Providers, Skills, Plugins, MCP
//! (`RemoteApprover` desktop-only allowlist), and native full-package Updates (`MaintenanceLock`
//! 3-state handover guard, zero `.nshpkg` OTA).

use nsh_core::prelude::*;
use nsh_design::{
    AlertVariant, BadgeVariant, ButtonSize, ButtonVariant, CardSize, CardVariant, InputType, field,
    field_label, input, toast_info,
};

use crate::store::{
    AccountLoginUiState, BokiStore, DesktopTab, MaintenanceLockState, ProviderKeyState,
};
use crate::ui::{
    action_button, body_text, caption_text, card_section, field_group_input, inline_notice,
    loading_spinner, mono_text, section_heading, status_chip,
};

/// Renders the active non-chat desktop workbench section.
pub fn workbench_view(store: BokiStore, tab: DesktopTab) -> impl IntoElement {
    let notice = computed(move || store.read(|s| s.last_notice.clone()));
    scroll()
        .keyboard_taps(KeyboardTaps::Handled)
        .flex_1()
        .child(
            view()
                .p_6()
                .gap_4()
                .child(when(
                    move || notice.with(Option::is_some),
                    move || {
                        inline_notice(
                            "desktop-workbench-notice",
                            AlertVariant::Warning,
                            crate::ui::locale::l("Notice"),
                            move || notice.get().unwrap_or_default(),
                            true,
                        )
                    },
                ))
                .child(match tab {
                    DesktopTab::General => super::settings::general(store).into_element(),
                    DesktopTab::Abilities => super::actions::abilities(store).into_element(),
                    DesktopTab::Connections => super::settings::connections(store).into_element(),
                    DesktopTab::Channels => super::actions::channels(store).into_element(),
                    DesktopTab::Device => super::actions::device(store).into_element(),
                    DesktopTab::Automation => super::actions::automation(store).into_element(),
                    DesktopTab::Accounts => accounts_panel(store).into_element(),
                    DesktopTab::Providers => providers_panel(store).into_element(),
                    DesktopTab::Skills => skills_panel(store).into_element(),
                    DesktopTab::Plugins => plugins_panel(store).into_element(),
                    DesktopTab::Mcp => mcp_panel(store).into_element(),
                    DesktopTab::Updates => updates_panel(store).into_element(),
                    DesktopTab::Team | DesktopTab::Chat | DesktopTab::Remote => {
                        view().into_element()
                    }
                }),
        )
}

pub(super) fn secret_field_input(
    test_id: &'static str,
    label_text: &'static str,
    placeholder_text: &'static str,
    value: Signal<SharedString>,
) -> impl IntoElement {
    field().child(field_label().child(label_text)).child(
        input()
            .test_id(test_id)
            .accessibility_label(label_text)
            .placeholder(placeholder_text)
            .input_type(InputType::Password)
            .auto_correct(false)
            .auto_capitalize(AutoCapitalize::None)
            .value(move || Some(value.get()))
            .on_change(move |v: &SharedString| value.set(v.clone())),
    )
}

fn accounts_panel(store: BokiStore) -> impl IntoElement {
    let accounts = computed(move || store.read(|s| s.accounts.clone()));
    let supported = computed(move || store.read(|s| s.supported_account_runtimes.clone()));
    let login_state = computed(move || store.read(|s| s.account_login.clone()));
    let login_busy = computed(move || {
        store.read(|s| matches!(s.account_login, AccountLoginUiState::Running { .. }))
    });
    let lock_blocked = computed(move || store.read(|s| s.maintenance_lock.blocks_mutations()));
    let selected_runtime = signal(SharedString::default());
    let new_label_val = signal(SharedString::default());
    let auth_code_val = signal(SharedString::default());

    view()
        .test_id("desktop-accounts-panel")
        .gap_3()
        .child(section_heading(crate::ui::locale::l("Accounts (M4-13)"), 1))
        .child(caption_text(
            crate::ui::locale::l("Personal Host runs in-process on desktop with single-writer DeviceRoot ownership."),
        ))
        .child(dynamic(move || {
            let runtimes = supported.get();
            untracked(move || {
                if runtimes.is_empty() {
                    return view().into_element();
                }
                let list = runtimes
                    .iter()
                    .map(|r| r.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                status_chip(
                    "desktop-account-runtimes-chip",
                    crate::ui::locale::local_format!("Multi-account runtimes: {list}","多账号运行时：{list}","多帳號執行環境：{list}"),
                    BadgeVariant::Outline,
                )
                .into_element()
            })
        }))
        .child(dynamic(move || {
            let state = login_state.get();
            untracked(move || match state {
                AccountLoginUiState::Idle => view().into_element(),
                AccountLoginUiState::Running {
                    runtime,
                    account_id,
                    url,
                    user_code,
                    needs_code: _,
                    code_submitted,
                } => {
                    let title = match account_id {
                        Some(id) if id.as_ref() == "default" => {
                            crate::ui::locale::local_format!("Signing in system default ({runtime})","正在登录系统默认账号（{runtime}）","正在登入系統預設帳號（{runtime}）")
                        }
                        Some(_) => crate::ui::locale::local_format!("Re-authenticating account ({runtime})","正在重新验证账号（{runtime}）","正在重新驗證帳號（{runtime}）"),
                        None => crate::ui::locale::local_format!("Signing in new account ({runtime})","正在登录新账号（{runtime}）","正在登入新帳號（{runtime}）"),
                    };
                    let status_copy = if code_submitted {
                        crate::ui::locale::l("Authorization code submitted; verifying account identity…")
                    } else if url.is_some() {
                        crate::ui::locale::l("Open the verified HTTPS sign-in link in your browser to continue.")
                    } else {
                        crate::ui::locale::l("Waiting for sign-in link from runtime…")
                    };
                    let has_url = url.is_some();
                    let body = view()
                        .gap_3()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(loading_spinner(
                                    "desktop-account-login-spinner",
                                    crate::ui::locale::l("Sign-in in progress"),
                                ))
                                .child(caption_text(status_copy)),
                        )
                        .when_some(url, |v, login_url| {
                            let url_copy = login_url.to_string();
                            v.child(
                                view()
                                    .gap_2()
                                    .child(mono_text(login_url))
                                    .child(view().flex_row().child(action_button(
                                        "desktop-account-login-copy-url-btn",
                                        crate::ui::locale::l("Copy sign-in URL"),
                                        ButtonVariant::Outline,
                                        ButtonSize::Sm,
                                        Some("copy"),
                                        false,
                                        move || {
                                            let url_owned = url_copy.clone();
                                            spawn(async move {
                                                let _ = set_clipboard_text(url_owned).await;
                                                toast_info(crate::ui::locale::l("Sign-in URL copied"));
                                            });
                                        },
                                    ))),
                            )
                        })
                        .when_some(user_code, |v, code_str| {
                            let code_copy = code_str.to_string();
                            v.child(
                                view()
                                    .gap_2()
                                    .child(mono_text(crate::ui::locale::local_format!("Verification code: {code_str}","验证码：{code_str}","驗證碼：{code_str}")))
                                    .child(view().flex_row().child(action_button(
                                        "desktop-account-login-copy-code-btn",
                                        crate::ui::locale::l("Copy code"),
                                        ButtonVariant::Outline,
                                        ButtonSize::Sm,
                                        Some("copy"),
                                        false,
                                        move || {
                                            let code_owned = code_copy.clone();
                                            spawn(async move {
                                                let _ = set_clipboard_text(code_owned).await;
                                                toast_info(crate::ui::locale::l("Verification code copied"));
                                            });
                                        },
                                    ))),
                            )
                        })
                        .when(!code_submitted && has_url, |v| {
                            v.child(
                                view()
                                    .gap_2()
                                    .child(secret_field_input(
                                        "desktop-account-login-code-input",
                                        crate::ui::locale::l("Authorization code (if prompted)"),
                                        crate::ui::locale::l("Paste one-time authorization code"),
                                        auth_code_val,
                                    ))
                                    .child(view().flex_row().gap_2().child(action_button(
                                        "desktop-account-login-submit-code-btn",
                                        crate::ui::locale::l("Submit code"),
                                        ButtonVariant::Default,
                                        ButtonSize::Sm,
                                        Some("shield-check"),
                                        move || auth_code_val.with(|c| c.trim().is_empty()),
                                        move || {
                                            let code = auth_code_val.get_untracked();
                                            auth_code_val.set(SharedString::default());
                                            store.submit_account_login_code(&code);
                                        },
                                    ))),
                            )
                        })
                        .child(view().flex_row().child(action_button(
                            "desktop-account-login-cancel-btn",
                            crate::ui::locale::l("Cancel sign-in"),
                            ButtonVariant::Outline,
                            ButtonSize::Sm,
                            Some("x"),
                            false,
                            move || {
                                auth_code_val.set(SharedString::default());
                                store.cancel_account_login();
                            },
                        )));
                    card_section(
                        "desktop-account-login-active-card",
                        title,
                        Some(
                            crate::ui::locale::l("Only HTTPS sign-in links matching the runtime descriptor's login origins are displayed.")
                                .into(),
                        ),
                        CardVariant::Default,
                        CardSize::Sm,
                        body,
                    )
                    .into_element()
                }
                AccountLoginUiState::Completed { summary, .. } => view()
                    .gap_2()
                    .child(inline_notice(
                        "desktop-account-login-completed",
                        AlertVariant::Default,
                        crate::ui::locale::l("Account signed in"),
                        summary,
                        true,
                    ))
                    .child(view().flex_row().child(action_button(
                        "desktop-account-login-dismiss-btn",
                        crate::ui::locale::l("Dismiss"),
                        ButtonVariant::Outline,
                        ButtonSize::Sm,
                        Some("x"),
                        false,
                        move || {
                            auth_code_val.set(SharedString::default());
                            store.cancel_account_login();
                        },
                    )))
                    .into_element(),
                AccountLoginUiState::Failed { runtime, message } => view()
                    .gap_2()
                    .child(inline_notice(
                        "desktop-account-login-failed",
                        AlertVariant::Destructive,
                        crate::ui::locale::local_format!("Sign-in failed ({runtime})","登录失败（{runtime}）","登入失敗（{runtime}）"),
                        message,
                        true,
                    ))
                    .child(view().flex_row().child(action_button(
                        "desktop-account-login-dismiss-btn",
                        crate::ui::locale::l("Dismiss"),
                        ButtonVariant::Outline,
                        ButtonSize::Sm,
                        Some("x"),
                        false,
                        move || {
                            auth_code_val.set(SharedString::default());
                            store.cancel_account_login();
                        },
                    )))
                    .into_element(),
            })
        }))
        .child(dynamic(move || {
            let runtimes = supported.get();
            untracked(move || {
                if runtimes.is_empty() {
                    return view().into_element();
                }
                let runtimes_for_pills = runtimes.clone();
                card_section(
                    "desktop-account-add-card",
                    crate::ui::locale::l("Add managed account"),
                    Some(
                        crate::ui::locale::l("Each managed account uses an isolated 0700 home directory under DeviceRoot.")
                            .into(),
                    ),
                    CardVariant::Default,
                    CardSize::Sm,
                    view()
                        .gap_3()
                        .child(
                            view()
                                .gap_1()
                                .child(caption_text(crate::ui::locale::l("Runtime")))
                                .child(dynamic(move || {
                                    let current = selected_runtime.get();
                                    let active = if !current.is_empty()
                                        && runtimes_for_pills.iter().any(|r| r == &current)
                                    {
                                        current
                                    } else {
                                        runtimes_for_pills.first().cloned().unwrap_or_default()
                                    };
                                    let pills = runtimes_for_pills.clone();
                                    untracked(move || {
                                        view()
                                            .flex_row()
                                            .flex_wrap()
                                            .gap_2()
                                            .children(pills.into_iter().map(move |rt| {
                                                let rt_set = rt.clone();
                                                let variant = if active == rt {
                                                    ButtonVariant::Default
                                                } else {
                                                    ButtonVariant::Outline
                                                };
                                                action_button(
                                                    "desktop-account-runtime-pill",
                                                    rt,
                                                    variant,
                                                    ButtonSize::Sm,
                                                    None,
                                                    false,
                                                    move || selected_runtime.set(rt_set.clone()),
                                                )
                                            }))
                                            .into_element()
                                    })
                                })),
                        )
                        .child(field_group_input(
                            "desktop-account-new-label-input",
                            crate::ui::locale::l("Optional display label"),
                            crate::ui::locale::l("Work Account"),
                            Some(crate::ui::locale::l("Leave blank to use the account email reported after sign-in.")),
                            false,
                            move || Some(new_label_val.get()),
                            false,
                            move |v: &SharedString| new_label_val.set(v.clone()),
                        ))
                        .child(view().flex_row().child(action_button(
                            "desktop-account-start-login-btn",
                            crate::ui::locale::l("Sign in new account"),
                            ButtonVariant::Default,
                            ButtonSize::Sm,
                            Some("shield-check"),
                            move || login_busy.get() || lock_blocked.get(),
                            move || {
                                let chosen = {
                                    let cur = selected_runtime.get_untracked();
                                    let list = store
                                        .read_untracked(|s| s.supported_account_runtimes.clone());
                                    if !cur.is_empty() && list.iter().any(|r| r == &cur) {
                                        cur
                                    } else {
                                        list.into_iter().next().unwrap_or_default()
                                    }
                                };
                                if chosen.is_empty() {
                                    return;
                                }
                                let label = new_label_val.get_untracked();
                                new_label_val.set(SharedString::default());
                                let label_opt =
                                    (!label.trim().is_empty()).then_some(label.as_ref());
                                store.start_account_login(&chosen, None, label_opt);
                            },
                        ))),
                )
                .into_element()
            })
        }))
        .child(dynamic(move || {
            let items = accounts.get();
            untracked(move || {
                if items.is_empty() {
                    return caption_text(crate::ui::locale::l("No accounts loaded yet.")).into_element();
                }
                view()
                    .gap_3()
                    .children(items.into_iter().map(move |acct| {
                        let runtime_pause = acct.runtime.clone();
                        let id_pause = acct.id.clone();
                        let runtime_rename = acct.runtime.clone();
                        let id_rename = acct.id.clone();
                        let runtime_del = acct.runtime.clone();
                        let id_del = acct.id.clone();
                        let runtime_quota = acct.runtime.clone();
                        let id_quota = acct.id.clone();
                        let runtime_login = acct.runtime.clone();
                        let id_login = acct.id.clone();
                        let next_paused = !acct.paused;
                        let draft_label = signal(acct.display_name.clone());
                        let (status_label, status_variant) = if acct.verification_required {
                            (crate::ui::locale::l("Needs re-auth"), BadgeVariant::Warning)
                        } else if acct.paused {
                            (crate::ui::locale::l("Paused"), BadgeVariant::Warning)
                        } else if acct.active {
                            (crate::ui::locale::l("Active"), BadgeVariant::Success)
                        } else {
                            (crate::ui::locale::l("Inactive"), BadgeVariant::Secondary)
                        };
                        let quota_summary = acct.quota_summary.clone();
                        let body = view()
                            .gap_2()
                            .child(
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(status_chip(
                                        "desktop-account-status",
                                        status_label,
                                        status_variant,
                                    ))
                                    .child(if acct.is_default {
                                        view()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .child(status_chip(
                                                "desktop-account-default-chip",
                                                crate::ui::locale::l("System default"),
                                                BadgeVariant::Outline,
                                            ))
                                            .when(acct.supports_quota_probe, |v| {
                                                let rt_q = runtime_quota.clone();
                                                v.child(action_button(
                                                    "desktop-account-default-quota-btn",
                                                    crate::ui::locale::l("Check quota"),
                                                    ButtonVariant::Outline,
                                                    ButtonSize::Sm,
                                                    Some("refresh-cw"),
                                                    false,
                                                    move || {
                                                        store.refresh_account_quota(&rt_q, None);
                                                    },
                                                ))
                                            })
                                            .when(acct.supports_login, |v| {
                                                let rt_l = runtime_login.clone();
                                                v.child(action_button(
                                                    "desktop-account-default-login-btn",
                                                    crate::ui::locale::l("Sign in default"),
                                                    ButtonVariant::Outline,
                                                    ButtonSize::Sm,
                                                    Some("shield-check"),
                                                    move || login_busy.get() || lock_blocked.get(),
                                                    move || {
                                                        store.start_account_login(
                                                            &rt_l,
                                                            Some("default"),
                                                            None,
                                                        );
                                                    },
                                                ))
                                            })
                                            .into_element()
                                    } else {
                                        view()
                                            .flex_row()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(action_button(
                                                "desktop-account-quota-btn",
                                                crate::ui::locale::l("Check quota"),
                                                ButtonVariant::Outline,
                                                ButtonSize::Sm,
                                                Some("refresh-cw"),
                                                false,
                                                move || {
                                                    store.refresh_account_quota(
                                                        &runtime_quota,
                                                        Some(&id_quota),
                                                    );
                                                },
                                            ))
                                            .child(action_button(
                                                "desktop-account-reauth-btn",
                                                crate::ui::locale::l("Re-authenticate"),
                                                if acct.verification_required {
                                                    ButtonVariant::Default
                                                } else {
                                                    ButtonVariant::Outline
                                                },
                                                ButtonSize::Sm,
                                                Some("shield-check"),
                                                move || login_busy.get() || lock_blocked.get(),
                                                move || {
                                                    store.start_account_login(
                                                        &runtime_login,
                                                        Some(&id_login),
                                                        None,
                                                    );
                                                },
                                            ))
                                            .child(action_button(
                                                "desktop-account-pause-btn",
                                                if acct.paused { crate::ui::locale::l("Resume") } else { crate::ui::locale::l("Pause") },
                                                ButtonVariant::Secondary,
                                                ButtonSize::Sm,
                                                None,
                                                false,
                                                move || {
                                                    store.set_account_paused(
                                                        &runtime_pause,
                                                        &id_pause,
                                                        next_paused,
                                                    );
                                                },
                                            ))
                                            .child(action_button(
                                                "desktop-account-delete-btn",
                                                crate::ui::locale::l("Delete"),
                                                ButtonVariant::Destructive,
                                                ButtonSize::Sm,
                                                Some("trash-2"),
                                                false,
                                                move || store.delete_account(&runtime_del, &id_del),
                                            ))
                                            .into_element()
                                    }),
                            )
                            .when_some(quota_summary, |v, quota| v.child(caption_text(quota)))
                            .when(!acct.is_default, |v| {
                                v.child(
                                    view()
                                        .flex_row()
                                        .items_end()
                                        .gap_2()
                                        .child(view().flex_1().child(field_group_input(
                                            "desktop-account-rename-input",
                                            crate::ui::locale::l("Display label"),
                                            crate::ui::locale::l("Work Account"),
                                            None,
                                            false,
                                            move || Some(draft_label.get()),
                                            false,
                                            move |v| draft_label.set(v.clone()),
                                        )))
                                        .child(action_button(
                                            "desktop-account-rename-btn",
                                            crate::ui::locale::l("Rename"),
                                            ButtonVariant::Secondary,
                                            ButtonSize::Sm,
                                            None,
                                            false,
                                            move || {
                                                store.rename_account(
                                                    &runtime_rename,
                                                    &id_rename,
                                                    &draft_label.get_untracked(),
                                                );
                                            },
                                        )),
                                )
                            });
                        card_section(
                            "desktop-account-card",
                            acct.display_name,
                            Some(acct.host_state),
                            CardVariant::Default,
                            CardSize::Sm,
                            body,
                        )
                    }))
                    .into_element()
            })
        }))
}

fn providers_panel(store: BokiStore) -> impl IntoElement {
    let providers = computed(move || store.read(|s| s.providers.clone()));
    let name_val = signal(SharedString::default());
    let protocol_val = signal(SharedString::from("openai-chat"));
    let url_val = signal(SharedString::default());
    let model_val = signal(SharedString::default());
    let key_val = signal(SharedString::default());

    view()
        .test_id("desktop-providers-panel")
        .gap_3()
        .child(section_heading(crate::ui::locale::l("Providers"), 1))
        .child(caption_text(
            crate::ui::locale::l("Provider keys remain desktop-only in OS KeyStore and are never projected to mobile or UI state."),
        ))
        .child(card_section(
            "desktop-provider-form-card",
            crate::ui::locale::l("Add or update provider"),
            Some(
                crate::ui::locale::l("Supports OpenAI Chat, OpenAI Responses, Anthropic Messages, and Google Generative AI with SSRF endpoint checks.")
                    .into(),
            ),
            CardVariant::Default,
            CardSize::Sm,
            view()
                .gap_3()
                .child(field_group_input(
                    "desktop-provider-name-input",
                    crate::ui::locale::l("Profile ref"),
                    "openai-main",
                    Some(crate::ui::locale::l("Lowercase slug (letters, digits, hyphens, underscores).")),
                    true,
                    move || Some(name_val.get()),
                    false,
                    move |v: &SharedString| name_val.set(v.clone()),
                ))
                .child(
                    view()
                        .gap_1()
                        .child(caption_text(crate::ui::locale::l("Protocol")))
                        .child(dynamic(move || {
                            let current = protocol_val.get();
                            untracked(move || {
                                const PROTOCOLS: [(&str, &str, &str); 4] = [
                                    (
                                        "desktop-provider-proto-openai-chat",
                                        "openai-chat",
                                        "OpenAI Chat",
                                    ),
                                    (
                                        "desktop-provider-proto-openai-responses",
                                        "openai-responses",
                                        "OpenAI Responses",
                                    ),
                                    (
                                        "desktop-provider-proto-anthropic-messages",
                                        "anthropic-messages",
                                        "Anthropic",
                                    ),
                                    (
                                        "desktop-provider-proto-google-generative-ai",
                                        "google-generative-ai",
                                        "Google AI",
                                    ),
                                ];
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap_2()
                                    .children(PROTOCOLS.into_iter().map(
                                        move |(test_id, slug, label)| {
                                            let variant = if current.as_ref() == slug {
                                                ButtonVariant::Default
                                            } else {
                                                ButtonVariant::Outline
                                            };
                                            action_button(
                                                test_id,
                                                label,
                                                variant,
                                                ButtonSize::Sm,
                                                None,
                                                false,
                                                move || protocol_val.set(SharedString::from(slug)),
                                            )
                                        },
                                    ))
                                    .into_element()
                            })
                        })),
                )
                .child(field_group_input(
                    "desktop-provider-url-input",
                    crate::ui::locale::l("Base URL"),
                    "https://api.openai.com/v1",
                    None,
                    true,
                    move || Some(url_val.get()),
                    false,
                    move |v: &SharedString| url_val.set(v.clone()),
                ))
                .child(field_group_input(
                    "desktop-provider-model-input",
                    crate::ui::locale::l("Model"),
                    "gpt-4.1",
                    None,
                    true,
                    move || Some(model_val.get()),
                    false,
                    move |v: &SharedString| model_val.set(v.clone()),
                ))
                .child(secret_field_input(
                    "desktop-provider-key-input",
                    crate::ui::locale::l("API key"),
                    crate::ui::locale::l("Optional API key (cleared immediately on save)"),
                    key_val,
                ))
                .child(view().flex_row().child(action_button(
                    "desktop-provider-save-btn",
                    crate::ui::locale::l("Save provider"),
                    ButtonVariant::Default,
                    ButtonSize::Sm,
                    Some("check"),
                    false,
                    move || {
                        let name = name_val.get_untracked();
                        let protocol = protocol_val.get_untracked();
                        let url = url_val.get_untracked();
                        let model = model_val.get_untracked();
                        let key = key_val.get_untracked();
                        key_val.set(SharedString::default());
                        store.save_provider(&name, &protocol, &url, &model, &key);
                    },
                ))),
        ))
        .child(dynamic(move || {
            let items = providers.get();
            untracked(move || {
                if items.is_empty() {
                    return caption_text(crate::ui::locale::l("No provider profiles configured.")).into_element();
                }
                view()
                    .gap_3()
                    .children(items.into_iter().map(move |prov| {
                        let name_rm = prov.name.clone();
                        let variant = match prov.key_state {
                            ProviderKeyState::Stored => BadgeVariant::Success,
                            ProviderKeyState::Missing => BadgeVariant::Warning,
                            ProviderKeyState::NotNeeded => BadgeVariant::Secondary,
                        };
                        card_section(
                            "desktop-provider-card",
                            prov.name,
                            Some(prov.model_hint),
                            CardVariant::Default,
                            CardSize::Sm,
                            view()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(status_chip(
                                    "desktop-provider-key-state",
                                    prov.key_state.label(),
                                    variant,
                                ))
                                .child(action_button(
                                    "desktop-provider-remove-btn",
                                    crate::ui::locale::l("Remove"),
                                    ButtonVariant::Destructive,
                                    ButtonSize::Sm,
                                    Some("trash-2"),
                                    false,
                                    move || store.remove_provider(&name_rm),
                                )),
                        )
                    }))
                    .into_element()
            })
        }))
}

fn skills_panel(store: BokiStore) -> impl IntoElement {
    let skills = computed(move || store.read(|s| s.skills.clone()));
    let id_val = signal(SharedString::default());
    let path_val = signal(SharedString::default());

    view()
        .test_id("desktop-skills-panel")
        .gap_3()
        .child(section_heading(crate::ui::locale::l("Skills"), 1))
        .child(caption_text(crate::ui::locale::l(
            "Validates SKILL.md frontmatter and pins SHA-256 digests with symlink rejection.",
        )))
        .child(card_section(
            "desktop-skill-form-card",
            crate::ui::locale::l("Pin local skill"),
            Some(
                crate::ui::locale::l(
                    "Provide an absolute path to a directory containing SKILL.md.",
                )
                .into(),
            ),
            CardVariant::Default,
            CardSize::Sm,
            view()
                .gap_3()
                .child(field_group_input(
                    "desktop-skill-id-input",
                    crate::ui::locale::l("Skill ID"),
                    "daily-summary",
                    None,
                    true,
                    move || Some(id_val.get()),
                    false,
                    move |v: &SharedString| id_val.set(v.clone()),
                ))
                .child(field_group_input(
                    "desktop-skill-path-input",
                    crate::ui::locale::l("Skill directory path"),
                    "/absolute/path/to/skill",
                    None,
                    true,
                    move || Some(path_val.get()),
                    false,
                    move |v: &SharedString| path_val.set(v.clone()),
                ))
                .child(view().flex_row().child(action_button(
                    "desktop-skill-pin-btn",
                    crate::ui::locale::l("Pin skill"),
                    ButtonVariant::Default,
                    ButtonSize::Sm,
                    Some("plus"),
                    false,
                    move || {
                        let id = id_val.get_untracked();
                        let path = path_val.get_untracked();
                        store.pin_skill(&id, &path);
                    },
                ))),
        ))
        .child(dynamic(move || {
            let items = skills.get();
            untracked(move || {
                if items.is_empty() {
                    return caption_text(crate::ui::locale::l("No skills pinned.")).into_element();
                }
                view()
                    .gap_3()
                    .children(items.into_iter().map(move |skill| {
                        let id_rm = skill.id.clone();
                        let subtitle = if skill.description.is_empty() {
                            skill.id.clone()
                        } else {
                            SharedString::from(format!("{} · {}", skill.id, skill.description))
                        };
                        card_section(
                            "desktop-skill-card",
                            skill.name,
                            Some(subtitle),
                            CardVariant::Default,
                            CardSize::Sm,
                            view()
                                .gap_2()
                                .child(caption_text(crate::ui::locale::local_format!(
                                    "{} files",
                                    "{} 个文件",
                                    "{} 個檔案",
                                    skill.files
                                )))
                                .child(mono_text(skill.digest))
                                .child(view().flex_row().child(action_button(
                                    "desktop-skill-remove-btn",
                                    crate::ui::locale::l("Remove"),
                                    ButtonVariant::Destructive,
                                    ButtonSize::Sm,
                                    Some("trash-2"),
                                    false,
                                    move || store.remove_skill(&id_rm),
                                ))),
                        )
                    }))
                    .into_element()
            })
        }))
}

fn plugins_panel(store: BokiStore) -> impl IntoElement {
    let plugins = computed(move || store.read(|s| s.plugins.clone()));
    let path_val = signal(SharedString::default());

    view()
        .test_id("desktop-plugins-panel")
        .gap_3()
        .child(section_heading(crate::ui::locale::l("Plugins"), 1))
        .child(caption_text(crate::ui::locale::l(
            "Installs Agent Plugins 1.1.0 folders via preview -> copy -> digest verification.",
        )))
        .child(card_section(
            "desktop-plugin-form-card",
            crate::ui::locale::l("Install plugin package"),
            Some(
                crate::ui::locale::l(
                    "Provide an absolute path to a plugin directory containing plugin.json.",
                )
                .into(),
            ),
            CardVariant::Default,
            CardSize::Sm,
            view()
                .gap_3()
                .child(field_group_input(
                    "desktop-plugin-path-input",
                    crate::ui::locale::l("Plugin directory path"),
                    "/absolute/path/to/plugin",
                    None,
                    true,
                    move || Some(path_val.get()),
                    false,
                    move |v: &SharedString| path_val.set(v.clone()),
                ))
                .child(view().flex_row().child(action_button(
                    "desktop-plugin-install-btn",
                    crate::ui::locale::l("Install plugin"),
                    ButtonVariant::Default,
                    ButtonSize::Sm,
                    Some("download"),
                    false,
                    move || {
                        let path = path_val.get_untracked();
                        store.install_plugin(&path);
                    },
                ))),
        ))
        .child(dynamic(move || {
            let items = plugins.get();
            untracked(move || {
                if items.is_empty() {
                    return caption_text(crate::ui::locale::l("No plugins installed."))
                        .into_element();
                }
                view()
                    .gap_3()
                    .children(items.into_iter().map(move |plugin| {
                        let name_rm = plugin.name.clone();
                        let summary = SharedString::from(crate::ui::locale::local_format!(
                            "Version {} · {} skills · {} MCP servers",
                            "版本 {} · {} 项技能 · {} 个 MCP 服务",
                            "版本 {} · {} 項技能 · {} 個 MCP 服務",
                            plugin.version,
                            plugin.skill_count,
                            plugin.mcp_count
                        ));
                        let diag_lines = plugin.diagnostics;
                        card_section(
                            "desktop-plugin-card",
                            plugin.name,
                            Some(summary),
                            CardVariant::Default,
                            CardSize::Sm,
                            view()
                                .gap_2()
                                .when(!diag_lines.is_empty(), |v| {
                                    v.child(
                                        view()
                                            .gap_1()
                                            .children(diag_lines.into_iter().map(caption_text)),
                                    )
                                })
                                .child(view().flex_row().child(action_button(
                                    "desktop-plugin-remove-btn",
                                    crate::ui::locale::l("Remove"),
                                    ButtonVariant::Destructive,
                                    ButtonSize::Sm,
                                    Some("trash-2"),
                                    false,
                                    move || store.remove_plugin(&name_rm),
                                ))),
                        )
                    }))
                    .into_element()
            })
        }))
}

fn mcp_panel(store: BokiStore) -> impl IntoElement {
    let servers = computed(move || store.read(|s| s.mcp_servers.clone()));
    let allowlist = computed(move || store.read(|s| s.mcp_allowlist.clone()));
    let name_val = signal(SharedString::default());
    let url_val = signal(SharedString::default());
    let token_val = signal(SharedString::default());
    let allow_url_val = signal(SharedString::default());
    let allow_tool_val = signal(SharedString::default());

    view()
        .test_id("desktop-mcp-panel")
        .gap_3()
        .child(section_heading(crate::ui::locale::l("MCP & RemoteApprover"), 1))
        .child(inline_notice(
            "desktop-mcp-policy-notice",
            AlertVariant::Default,
            crate::ui::locale::l("Desktop-only AlwaysAllow"),
            crate::ui::locale::l("Paired phones can only approve or reject single ToolGate requests; AlwaysAllow lives strictly on desktop."),
            false,
        ))
        .child(card_section(
            "desktop-mcp-form-card",
            crate::ui::locale::l("Register remote MCP server"),
            Some(crate::ui::locale::l("Streamable HTTP only (HTTPS or loopback HTTP; no fixed headers).").into()),
            CardVariant::Default,
            CardSize::Sm,
            view()
                .gap_3()
                .child(field_group_input(
                    "desktop-mcp-name-input",
                    crate::ui::locale::l("Server name"),
                    "docs",
                    Some(crate::ui::locale::l("Letters, digits, underscores, or hyphens.")),
                    true,
                    move || Some(name_val.get()),
                    false,
                    move |v: &SharedString| name_val.set(v.clone()),
                ))
                .child(field_group_input(
                    "desktop-mcp-url-input",
                    crate::ui::locale::l("Server URL"),
                    "https://mcp.example/mcp",
                    None,
                    true,
                    move || Some(url_val.get()),
                    false,
                    move |v: &SharedString| url_val.set(v.clone()),
                ))
                .child(secret_field_input(
                    "desktop-mcp-token-input",
                    crate::ui::locale::l("Bearer token"),
                    crate::ui::locale::l("Optional bearer token (stored in KeyStore)"),
                    token_val,
                ))
                .child(view().flex_row().child(action_button(
                    "desktop-mcp-add-btn",
                    crate::ui::locale::l("Add MCP server"),
                    ButtonVariant::Default,
                    ButtonSize::Sm,
                    Some("plus"),
                    false,
                    move || {
                        let name = name_val.get_untracked();
                        let url = url_val.get_untracked();
                        let token = token_val.get_untracked();
                        token_val.set(SharedString::default());
                        let token_opt = (!token.trim().is_empty()).then_some(token.as_ref());
                        store.add_remote_mcp(&name, &url, token_opt);
                    },
                ))),
        ))
        .child(dynamic(move || {
            let items = servers.get();
            untracked(move || {
                if items.is_empty() {
                    return caption_text(crate::ui::locale::l("No remote MCP servers registered.")).into_element();
                }
                view()
                    .gap_3()
                    .children(items.into_iter().map(move |srv| {
                        let id_rm = srv.id.clone();
                        let url_sel = srv.url.clone();
                        card_section(
                            "desktop-mcp-card",
                            srv.name,
                            Some(srv.transport_note),
                            CardVariant::Default,
                            CardSize::Sm,
                            view()
                                .gap_2()
                                .child(mono_text(srv.url.clone()))
                                .child(super::actions::tool_menu(store, srv.id, srv.url))
                                .child(
                                    view()
                                        .flex_row()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(action_button(
                                            "desktop-mcp-select-btn",
                                            crate::ui::locale::l("Target for allowlist"),
                                            ButtonVariant::Outline,
                                            ButtonSize::Sm,
                                            None,
                                            false,
                                            move || allow_url_val.set(url_sel.clone()),
                                        ))
                                        .child(action_button(
                                            "desktop-mcp-remove-btn",
                                            crate::ui::locale::l("Remove"),
                                            ButtonVariant::Destructive,
                                            ButtonSize::Sm,
                                            Some("trash-2"),
                                            false,
                                            move || store.remove_remote_mcp(&id_rm),
                                        )),
                                ),
                        )
                    }))
                    .into_element()
            })
        }))
        .child(super::actions::disconnected_tools(store))
        .child(card_section(
            "desktop-mcp-allowlist-card",
            crate::ui::locale::l("Tool allowlist (ADR-0013)"),
            Some(crate::ui::locale::l("Bound to (canonical_server_url, tool_name). Defaults to the first registered server if URL is blank.").into()),
            CardVariant::Default,
            CardSize::Sm,
            view()
                .gap_3()
                .child(field_group_input(
                    "desktop-mcp-allow-url-input",
                    crate::ui::locale::l("Server URL override"),
                    crate::ui::locale::l("Leave blank to use first registered server"),
                    None,
                    true,
                    move || Some(allow_url_val.get()),
                    false,
                    move |v: &SharedString| allow_url_val.set(v.clone()),
                ))
                .child(field_group_input(
                    "desktop-mcp-allow-tool-input",
                    crate::ui::locale::l("Tool name"),
                    "search_docs",
                    None,
                    true,
                    move || Some(allow_tool_val.get()),
                    false,
                    move |v: &SharedString| allow_tool_val.set(v.clone()),
                ))
                .child(view().flex_row().child(action_button(
                    "desktop-mcp-allow-btn",
                    crate::ui::locale::l("Allow tool"),
                    ButtonVariant::Secondary,
                    ButtonSize::Sm,
                    Some("shield-check"),
                    false,
                    move || {
                        let explicit_url = allow_url_val.get_untracked();
                        let server_url = if explicit_url.trim().is_empty() {
                            store.read_untracked(|s| {
                                s.mcp_servers
                                    .first()
                                    .map(|srv| srv.url.clone())
                                    .unwrap_or_default()
                            })
                        } else {
                            explicit_url
                        };
                        let tool = allow_tool_val.get_untracked();
                        allow_tool_val.set(SharedString::default());
                        store.allow_mcp_tool(&server_url, &tool);
                    },
                ))),
        ))
        .child(dynamic(move || {
            let entries = allowlist.get();
            untracked(move || {
                if entries.is_empty() {
                    return caption_text(crate::ui::locale::l("No allowlisted MCP tools.")).into_element();
                }
                view()
                    .gap_2()
                    .children(entries.into_iter().map(move |entry| {
                        let url_rev = entry.server_url.clone();
                        let tool_rev = entry.tool_name.clone();
                        card_section(
                            "desktop-mcp-allowlist-entry",
                            entry.tool_name,
                            Some(entry.server_url),
                            CardVariant::Default,
                            CardSize::Sm,
                            view().flex_row().child(action_button(
                                "desktop-mcp-revoke-btn",
                                crate::ui::locale::l("Revoke"),
                                ButtonVariant::Destructive,
                                ButtonSize::Sm,
                                Some("x"),
                                false,
                                move || store.revoke_mcp_tool(&url_rev, &tool_rev),
                            )),
                        )
                    }))
                    .into_element()
            })
        }))
}

fn updates_panel(store: BokiStore) -> impl IntoElement {
    let lock = computed(move || store.read(|s| s.maintenance_lock.clone()));
    view().test_id("desktop-updates-panel").gap_4()
        .child(section_heading(crate::ui::locale::l("Software update"),1))
        .child(body_text(format!("Boki {}",crate::updates::VERSION)))
        .child(caption_text(if crate::updates::configured(){crate::ui::locale::l("Only signed, complete application bundles are accepted.")}else{crate::ui::locale::l("This local build has no configured release channel. Automatic updates are off.")}))
        .child(when(crate::updates::configured,move||action_button("check-updates",crate::ui::locale::l("Check for updates"),ButtonVariant::Default,ButtonSize::Sm,Some("refresh-cw"),move||lock.get().blocks_mutations(),move||store.check_update())))
        .child(section_heading(crate::ui::locale::l("Maintenance"),2))
        .child(body_text(move||lock.get().label()))
        .child(caption_text(crate::ui::locale::l("Pause new desktop requests before maintenance. Existing work must finish before installation.")))
        .child(dynamic(move||match lock.get(){
            MaintenanceLockState::Checking|MaintenanceLockState::Installing=>view().into_element(),
            MaintenanceLockState::Unlocked|MaintenanceLockState::Failed{..}=>action_button("desktop-lock-drain",crate::ui::locale::l("Pause new requests"),ButtonVariant::Outline,ButtonSize::Sm,Some("clock"),false,move||store.set_maintenance_lock(MaintenanceLockState::Draining{reason:crate::ui::locale::l("Preparing native package handover").into()})).into_element(),
            state=>{
                let mut buttons=view().flex_row().gap_2();
                if matches!(state,MaintenanceLockState::ReadyForHandover{..}){
                    buttons=buttons.child(action_button("install-update",crate::ui::locale::l("Install and restart"),ButtonVariant::Default,ButtonSize::Sm,Some("download"),false,move||store.set_maintenance_lock(MaintenanceLockState::Installing)));
                }
                buttons.child(action_button("desktop-lock-unlock",crate::ui::locale::l("Resume without installing"),ButtonVariant::Outline,ButtonSize::Sm,None,false,move||store.set_maintenance_lock(MaintenanceLockState::Unlocked))).into_element()
            }
        }))
}
