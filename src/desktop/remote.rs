//! Desktop opt-in Mobile Remote pairing panel (loopback listener default OFF, outbound encrypted
//! Relay, opt-in LAN / Tailnet Direct, and active phone revocation backed by
//! `PhoneCommitCoordinator`).

use nsh_base::theme;
use nsh_core::prelude::*;
use nsh_design::{
    AlertVariant, BadgeVariant, ButtonSize, ButtonVariant, CardSize, CardVariant, toast_error,
    toast_info,
};

use crate::store::{BokiStore, RelayUiState};
use crate::ui::{
    action_button, body_text, caption_text, card_section, field_group_input, inline_notice,
    mono_text, section_heading, setting_switch, status_chip,
};

/// Opt-in desktop Mobile Remote pairing, Relay, Direct, and active device revocation panel.
pub fn remote_panel(store: BokiStore) -> impl IntoElement {
    let paired_phones = computed(move || store.read(|s| s.paired_phones.clone()));
    let discovered_routes = computed(move || store.read(|s| s.discovered_routes.clone()));
    let relay_state = computed(move || store.read(|s| s.relay_state.clone()));

    scroll()
        .keyboard_taps(KeyboardTaps::Handled)
        .flex_1()
        .child(
        view()
            .test_id("desktop-remote-panel")
            .p_6()
            .gap_4()
            .child(section_heading(crate::ui::locale::l("Mobile Remote"), 1))
            .child(inline_notice(
                "desktop-remote-security-note",
                AlertVariant::Default,
                crate::ui::locale::l("Default-off remote transports"),
                crate::ui::locale::l("Remote access is off by default. Loopback and LAN can listen for connections. Relay is outbound. Local tools may use a separate gateway."),
                false,
            ))
            .child(card_section(
                "desktop-relay-card",
                crate::ui::locale::l("Encrypted Relay"),
                Some(crate::ui::locale::l("Outbound WebSocket relay (0 listening ports; stores no keys or plaintext).").into()),
                CardVariant::Default,
                CardSize::Sm,
                view()
                    .gap_3()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(setting_switch(
                                "desktop-remote-relay-switch",
                                crate::ui::locale::l("Enable Encrypted Relay"),
                                move || store.read(|s| s.relay_enabled),
                                false,
                                move |checked: &bool| store.set_relay_enabled(*checked),
                            ))
                            .child(dynamic(move || {
                                let state = relay_state.get();
                                let variant = match &state {
                                    RelayUiState::Connected { .. } => BadgeVariant::Success,
                                    RelayUiState::Connecting => BadgeVariant::Secondary,
                                    RelayUiState::Superseded => BadgeVariant::Warning,
                                    RelayUiState::Offline { .. } => BadgeVariant::Destructive,
                                    RelayUiState::Disabled => BadgeVariant::Outline,
                                };
                                status_chip("desktop-relay-status-badge", state.label(), variant)
                            })),
                    )
                    .child(field_group_input(
                        "desktop-remote-relay-input",
                        crate::ui::locale::l("Relay URL (HTTPS/WSS)"),
                        "https://relay.example",
                        Some(crate::ui::locale::l("Room URL is derived from this Host's P-256 identity.")),
                        true,
                        move || Some(store.read(|s| s.relay_url.clone())),
                        false,
                        move |value: &SharedString| store.set_relay_url(value.clone()),
                    ))
                    .child(when(
                        move || {
                            store.read(|s| matches!(s.relay_state, RelayUiState::Connected { .. }))
                        },
                        move || {
                            mono_text(move || {
                                store.read(|s| match &s.relay_state {
                                    RelayUiState::Connected { room_url } => room_url.clone(),
                                    _ => SharedString::default(),
                                })
                            })
                        },
                    ))
                    .child(when(
                        move || {
                            store.read(|s| matches!(s.relay_state, RelayUiState::Superseded))
                        },
                        move || {
                            view()
                                .gap_2()
                                .child(inline_notice(
                                    "desktop-relay-superseded-banner",
                                    AlertVariant::Warning,
                                    crate::ui::locale::l("Relay superseded"),
                                    crate::ui::locale::l("Another host claimed this room. Standby uses zero auto-reconnect until you resume."),
                                    true,
                                ))
                                .child(view().flex_row().child(action_button(
                                    "desktop-remote-resume-relay-btn",
                                    crate::ui::locale::l("Resume Relay"),
                                    ButtonVariant::Default,
                                    ButtonSize::Sm,
                                    Some("refresh-cw"),
                                    false,
                                    move || store.resume_relay(),
                                )))
                        },
                    )),
            ))
            .child(card_section(
                "desktop-lan-direct-card",
                crate::ui::locale::l("LAN / Tailnet Direct"),
                Some(crate::ui::locale::l("Opt-in /remote/v1/ws-only fast path for same-LAN or Tailscale devices.").into()),
                CardVariant::Default,
                CardSize::Sm,
                view()
                    .gap_3()
                    .child(setting_switch(
                        "desktop-lan-direct-switch",
                        crate::ui::locale::l("Allow LAN / Tailnet Direct"),
                        move || store.read(|s| s.lan_direct_enabled),
                        false,
                        move |checked: &bool| store.set_lan_direct_enabled(*checked),
                    ))
                    .child(field_group_input(
                        "desktop-tailnet-addr-input",
                        crate::ui::locale::l("Tailscale address"),
                        "100.101.7.3",
                        Some(crate::ui::locale::l("Optional userspace Tailscale address (ip or ip:port).")),
                        true,
                        move || Some(store.read(|s| s.manual_tailnet_addr.clone())),
                        false,
                        move |value: &SharedString| store.set_manual_tailnet_addr(value.clone()),
                    ))
                    .child(dynamic(move || {
                        let routes = discovered_routes.get();
                        untracked(move || {
                            if routes.is_empty() {
                                return caption_text(crate::ui::locale::l("No direct routes advertised."))
                                    .into_element();
                            }
                            view()
                                .gap_1()
                                .children(routes.into_iter().map(mono_text))
                                .into_element()
                        })
                    })),
            ))
            .child(card_section(
                "desktop-remote-toggle-card",
                crate::ui::locale::l("Loopback listener"),
                Some(crate::ui::locale::l("Opt-in P4 user-owned HTTPS/WSS tunnel.").into()),
                CardVariant::Default,
                CardSize::Sm,
                view()
                    .gap_3()
                    .child(setting_switch(
                        "desktop-remote-enable-switch",
                        crate::ui::locale::l("Enable 127.0.0.1 remote listener"),
                        move || store.read(|s| s.pairing.listener_enabled),
                        false,
                        move |checked: &bool| store.set_remote_listener_enabled(*checked),
                    ))
                    .child(field_group_input(
                        "desktop-remote-tunnel-input",
                        crate::ui::locale::l("Tunnel URL (HTTPS/WSS)"),
                        "https://your-tunnel.example",
                        Some(crate::ui::locale::l("User-owned tunnel endpoint embedded in the pairing QR.")),
                        true,
                        move || Some(store.read(|s| s.pairing.tunnel_url.clone())),
                        false,
                        move |value: &SharedString| store.set_remote_tunnel_url(value.clone()),
                    )),
            ))
            .child(when(
                move || {
                    store.read(|s| {
                        s.pairing.listener_enabled
                            || matches!(s.relay_state, RelayUiState::Connected { .. })
                            || s.pairing.pairing_uri.is_some()
                    })
                },
                move || {
                    card_section(
                        "desktop-pairing-qr-card",
                        crate::ui::locale::l("Pairing QR & URI"),
                        Some(crate::ui::locale::l("429 scanner noise never consumes or invalidates the active QR.").into()),
                        CardVariant::Default,
                        CardSize::Sm,
                        view()
                            .gap_2()
                            .child(
                                view()
                                    .p_4()
                                    .rounded(move || theme().radius)
                                    .border_1()
                                    .border_color(move || theme().border)
                                    .bg(move || theme().muted)
                                    .gap_1()
                                    .accessible(true)
                                    .label(crate::ui::locale::l("Pairing QR payload"))
                                    .child(dynamic(move||match store.read(|s|s.pairing.pairing_uri.clone()){
                                        Some(uri)=>super::qr("desktop-pairing-qr",crate::ui::locale::l("Scan to pair a phone"),&uri,2),
                                        None=>view().into_element(),
                                    }))
                                    .child(body_text(move || {
                                        if store.read(|s| s.pairing.pairing_uri.is_some()) {
                                            SharedString::from(crate::ui::locale::l("QR Pairing Ready"))
                                        } else {
                                            SharedString::from(
                                                crate::ui::locale::l("Single-use QR redeemed or waiting for HTTPS tunnel / Relay room URL"),
                                            )
                                        }
                                    }))
                                    .child(mono_text(move || {
                                        store.read(|s| {
                                            s.pairing
                                                .pairing_uri
                                                .clone()
                                                .unwrap_or_default()
                                        })
                                    }))
                                    .child(caption_text(move || {
                                        store.read(|s| {
                                            let relay_connected = matches!(
                                                s.relay_state,
                                                RelayUiState::Connected { .. }
                                            );
                                            if s.pairing.listener_enabled {
                                                SharedString::from(crate::ui::locale::local_format!("Bind {} · expires in {}s","监听 {} · {} 秒后过期","監聽 {} · {} 秒後過期",
                                                    s.pairing.bind_addr,
                                                    s.pairing.qr_expires_in_secs
                                                ))
                                            } else if relay_connected {
                                                SharedString::from(crate::ui::locale::local_format!("Relay room · expires in {}s","中继房间 · {} 秒后过期","中繼房間 · {} 秒後過期",
                                                    s.pairing.qr_expires_in_secs
                                                ))
                                            } else {
                                                SharedString::from(crate::ui::locale::local_format!("Expires in {}s","{} 秒后过期","{} 秒後過期",
                                                    s.pairing.qr_expires_in_secs
                                                ))
                                            }
                                        })
                                    })),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(action_button(
                                        "desktop-copy-pairing-uri",
                                        crate::ui::locale::l("Copy pairing URI"),
                                        ButtonVariant::Outline,
                                        ButtonSize::Sm,
                                        Some("copy"),
                                        move || store.read(|s| s.pairing.pairing_uri.is_none()),
                                        move || {
                                            let uri = store.read_untracked(|s| {
                                                s.pairing.pairing_uri.clone().unwrap_or_default()
                                            });
                                            let uri_owned = uri.to_string();
                                            spawn(async move {
                                                let _ = set_clipboard_text(uri_owned).await;
                                                toast_info(crate::ui::locale::l("Pairing URI copied"));
                                            });
                                        },
                                    ))
                                    .child(action_button(
                                        "desktop-new-pairing-qr-btn",
                                        crate::ui::locale::l("New pairing QR"),
                                        ButtonVariant::Secondary,
                                        ButtonSize::Sm,
                                        Some("refresh-cw"),
                                        false,
                                        move || {
                                            if let Err(err) = store.mint_new_pairing_qr() {
                                                toast_error(err);
                                            }
                                        },
                                    )),
                            ),
                    )
                },
            ))
            .child(when(
                move || store.read(|s| s.last_notice.is_some()),
                move || {
                    caption_text(move || {
                        store.read(|s| s.last_notice.clone().unwrap_or_default())
                    })
                },
            ))
            .child(card_section(
                "desktop-paired-phones-card",
                crate::ui::locale::l("Active paired phones"),
                Some(crate::ui::locale::l("Revocation persists outside snapshot backups with 0600 mode.").into()),
                CardVariant::Default,
                CardSize::Sm,
                dynamic(move || {
                    let phones = paired_phones.get();
                    untracked(move || {
                        if phones.is_empty() {
                            return caption_text(crate::ui::locale::l("No paired phones yet.")).into_element();
                        }
                        view()
                            .gap_2()
                            .children(phones.into_iter().map(move |phone| {
                                let pid = phone.phone_id.clone();
                                view()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .p_2()
                                    .rounded(move || theme().radius)
                                    .border_1()
                                    .border_color(move || theme().border)
                                    .child(
                                        view()
                                            .gap_0p5()
                                            .child(body_text(phone.device_name))
                                            .child(caption_text(format!(
                                                "{} · {}",
                                                phone.phone_id, phone.last_seen
                                            ))),
                                    )
                                    .child(if phone.revoked {
                                        status_chip(
                                            "desktop-phone-revoked-chip",
                                            crate::ui::locale::l("Revoked"),
                                            BadgeVariant::Destructive,
                                        )
                                        .into_element()
                                    } else {
                                        action_button(
                                            "desktop-revoke-phone-btn",
                                            crate::ui::locale::l("Revoke"),
                                            ButtonVariant::Destructive,
                                            ButtonSize::Sm,
                                            Some("x"),
                                            false,
                                            move || store.revoke_phone(&pid),
                                        )
                                        .into_element()
                                    })
                            }))
                            .into_element()
                    })
                }),
            )),
    )
}
