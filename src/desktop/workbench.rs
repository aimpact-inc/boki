//! Desktop workbench management views: Multi-Account (M4-13), Providers, Skills, Plugins, MCP
//! (`RemoteApprover` desktop-only `AlwaysAllow`), and native full-package Updates
//! (`MaintenanceLock` 3-state handover guard, zero `.nshpkg` OTA).

use nsh_core::prelude::*;
use nsh_design::{AlertVariant, BadgeVariant, ButtonSize, ButtonVariant, CardSize, CardVariant};

use crate::store::{BokiStore, DesktopTab, MaintenanceLockState};
use crate::ui::{
    action_button, body_text, caption_text, card_section, inline_notice, section_heading,
    setting_switch, status_chip,
};

/// Renders the active non-chat desktop workbench section.
pub fn workbench_view(store: BokiStore, tab: DesktopTab) -> impl IntoElement {
    scroll()
        .keyboard_taps(KeyboardTaps::Handled)
        .flex_1()
        .child(view().p_6().gap_4().child(match tab {
            DesktopTab::Accounts => accounts_panel(store).into_element(),
            DesktopTab::Providers => providers_panel(store).into_element(),
            DesktopTab::Skills => skills_panel(store).into_element(),
            DesktopTab::Plugins => plugins_panel(store).into_element(),
            DesktopTab::Mcp => mcp_panel(store).into_element(),
            DesktopTab::Updates => updates_panel(store).into_element(),
            DesktopTab::Chat | DesktopTab::Remote => view().into_element(),
        }))
}

fn accounts_panel(store: BokiStore) -> impl IntoElement {
    let items = store.read_untracked(|s| s.accounts.clone());
    view()
        .test_id("desktop-accounts-panel")
        .gap_3()
        .child(section_heading("Accounts (M4-13)", 1))
        .child(caption_text(
            "Personal Host runs in-process on desktop with single-writer DeviceRoot ownership.",
        ))
        .children(items.into_iter().map(|acct| {
            card_section(
                "desktop-account-card",
                acct.display_name,
                Some(acct.host_state),
                CardVariant::Default,
                CardSize::Sm,
                status_chip(
                    "desktop-account-status",
                    if acct.active { "Active" } else { "Inactive" },
                    if acct.active {
                        BadgeVariant::Success
                    } else {
                        BadgeVariant::Secondary
                    },
                ),
            )
        }))
}

fn providers_panel(store: BokiStore) -> impl IntoElement {
    let ids =
        store.read_untracked(|s| s.providers.iter().map(|p| p.id.clone()).collect::<Vec<_>>());
    view()
        .test_id("desktop-providers-panel")
        .gap_3()
        .child(section_heading("Providers", 1))
        .child(caption_text(
            "Provider keys remain desktop-only and are never projected to mobile.",
        ))
        .children(ids.into_iter().map(move |id| {
            let id_read = id.clone();
            let id_toggle = id.clone();
            let name = store.read_untracked(|s| {
                s.providers
                    .iter()
                    .find(|p| p.id == id_read)
                    .map(|p| p.name.clone())
                    .unwrap_or_default()
            });
            let hint = store.read_untracked(|s| {
                s.providers
                    .iter()
                    .find(|p| p.id == id_read)
                    .map(|p| p.model_hint.clone())
                    .unwrap_or_default()
            });
            card_section(
                "desktop-provider-card",
                name,
                Some(hint),
                CardVariant::Default,
                CardSize::Sm,
                setting_switch(
                    "desktop-provider-switch",
                    "Enabled",
                    move || {
                        store.read(|s| {
                            s.providers
                                .iter()
                                .find(|p| p.id == id_read)
                                .is_some_and(|p| p.enabled)
                        })
                    },
                    false,
                    move |checked: &bool| store.toggle_provider(&id_toggle, *checked),
                ),
            )
        }))
}

fn skills_panel(store: BokiStore) -> impl IntoElement {
    let ids = store.read_untracked(|s| s.skills.iter().map(|p| p.id.clone()).collect::<Vec<_>>());
    view()
        .test_id("desktop-skills-panel")
        .gap_3()
        .child(section_heading("Skills", 1))
        .children(ids.into_iter().map(move |id| {
            let id_read = id.clone();
            let id_toggle = id.clone();
            let (name, scope) = store.read_untracked(|s| {
                s.skills
                    .iter()
                    .find(|p| p.id == id_read)
                    .map(|p| (p.name.clone(), p.scope.clone()))
                    .unwrap_or_default()
            });
            card_section(
                "desktop-skill-card",
                name,
                Some(scope),
                CardVariant::Default,
                CardSize::Sm,
                setting_switch(
                    "desktop-skill-switch",
                    "Enabled",
                    move || {
                        store.read(|s| {
                            s.skills
                                .iter()
                                .find(|p| p.id == id_read)
                                .is_some_and(|p| p.enabled)
                        })
                    },
                    false,
                    move |checked: &bool| store.toggle_skill(&id_toggle, *checked),
                ),
            )
        }))
}

fn plugins_panel(store: BokiStore) -> impl IntoElement {
    let ids = store.read_untracked(|s| s.plugins.iter().map(|p| p.id.clone()).collect::<Vec<_>>());
    view()
        .test_id("desktop-plugins-panel")
        .gap_3()
        .child(section_heading("Plugins", 1))
        .children(ids.into_iter().map(move |id| {
            let id_read = id.clone();
            let id_toggle = id.clone();
            let (name, version) = store.read_untracked(|s| {
                s.plugins
                    .iter()
                    .find(|p| p.id == id_read)
                    .map(|p| (p.name.clone(), p.version.clone()))
                    .unwrap_or_default()
            });
            card_section(
                "desktop-plugin-card",
                name,
                Some(SharedString::from(format!("Version {version}"))),
                CardVariant::Default,
                CardSize::Sm,
                setting_switch(
                    "desktop-plugin-switch",
                    "Enabled",
                    move || {
                        store.read(|s| {
                            s.plugins
                                .iter()
                                .find(|p| p.id == id_read)
                                .is_some_and(|p| p.enabled)
                        })
                    },
                    false,
                    move |checked: &bool| store.toggle_plugin(&id_toggle, *checked),
                ),
            )
        }))
}

fn mcp_panel(store: BokiStore) -> impl IntoElement {
    let ids = store.read_untracked(|s| {
        s.mcp_servers
            .iter()
            .map(|p| p.id.clone())
            .collect::<Vec<_>>()
    });
    view()
        .test_id("desktop-mcp-panel")
        .gap_3()
        .child(section_heading("MCP & RemoteApprover", 1))
        .child(inline_notice(
            "desktop-mcp-policy-notice",
            AlertVariant::Default,
            "Desktop-only AlwaysAllow",
            "Paired phones can only approve or reject single ToolGate requests; AlwaysAllow lives strictly on desktop.",
            false,
        ))
        .children(ids.into_iter().map(move |id| {
            let id_read = id.clone();
            let id_toggle = id.clone();
            let (name, note) = store.read_untracked(|s| {
                s.mcp_servers
                    .iter()
                    .find(|p| p.id == id_read)
                    .map(|p| (p.name.clone(), p.transport_note.clone()))
                    .unwrap_or_default()
            });
            card_section(
                "desktop-mcp-card",
                name,
                Some(note),
                CardVariant::Default,
                CardSize::Sm,
                setting_switch(
                    "desktop-mcp-always-allow",
                    "AlwaysAllow (Desktop-only)",
                    move || {
                        store.read(|s| {
                            s.mcp_servers
                                .iter()
                                .find(|p| p.id == id_read)
                                .is_some_and(|p| p.always_allow_desktop_only)
                        })
                    },
                    false,
                    move |checked: &bool| store.toggle_mcp_always_allow(&id_toggle, *checked),
                ),
            )
        }))
}

fn updates_panel(store: BokiStore) -> impl IntoElement {
    view()
        .test_id("desktop-updates-panel")
        .gap_3()
        .child(section_heading("Updates & MaintenanceLock", 1))
        .child(caption_text(
            "Native full-package updates only (nsh-updater handover). No .nshpkg OTA bundles are loaded.",
        ))
        .child(card_section(
            "desktop-lock-card",
            "Handover guard state",
            Some("Coordinates in-flight writes before replacing the desktop binary.".into()),
            CardVariant::Default,
            CardSize::Sm,
            view()
                .gap_3()
                .child(body_text(move || {
                    store.read(|s| s.maintenance_lock.label())
                }))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .gap_2()
                        .child(action_button(
                            "desktop-lock-drain",
                            "Begin drain",
                            ButtonVariant::Secondary,
                            ButtonSize::Sm,
                            Some("clock"),
                            false,
                            move || {
                                store.set_maintenance_lock(MaintenanceLockState::Draining {
                                    reason: "Preparing native package handover".into(),
                                });
                            },
                        ))
                        .child(action_button(
                            "desktop-lock-ready",
                            "Mark ready",
                            ButtonVariant::Default,
                            ButtonSize::Sm,
                            Some("shield-check"),
                            false,
                            move || {
                                store.set_maintenance_lock(
                                    MaintenanceLockState::ReadyForHandover {
                                        version: "0.2.0".into(),
                                    },
                                );
                            },
                        ))
                        .child(action_button(
                            "desktop-lock-unlock",
                            "Unlock",
                            ButtonVariant::Outline,
                            ButtonSize::Sm,
                            Some("rotate-ccw"),
                            false,
                            move || store.set_maintenance_lock(MaintenanceLockState::Unlocked),
                        )),
                ),
        ))
}
