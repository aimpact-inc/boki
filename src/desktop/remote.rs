//! Desktop opt-in Mobile Remote pairing panel (default OFF = 0 TCP listener ports) and active
//! phone revocation panel backed by `PhoneCommitCoordinator`.

use nsh_base::theme;
use nsh_core::prelude::*;
use nsh_design::{
    AlertVariant, BadgeVariant, ButtonSize, ButtonVariant, CardSize, CardVariant, toast_error,
    toast_info,
};

use crate::store::BokiStore;
use crate::ui::{
    action_button, body_text, caption_text, card_section, field_group_input, inline_notice,
    mono_text, section_heading, setting_switch, status_chip,
};

/// Opt-in desktop Mobile Remote pairing and active device revocation panel.
pub fn remote_panel(store: BokiStore) -> impl IntoElement {
    let paired_phones = computed(move || store.read(|s| s.paired_phones.clone()));
    scroll()
        .keyboard_taps(KeyboardTaps::Handled)
        .flex_1()
        .child(
        view()
            .test_id("desktop-remote-panel")
            .p_6()
            .gap_4()
            .child(section_heading("Mobile Remote", 1))
            .child(inline_notice(
                "desktop-remote-security-note",
                AlertVariant::Default,
                "Default-off loopback listener",
                "While disabled, Boki opens 0 TCP ports. When enabled, it binds 127.0.0.1 only for a user-owned HTTPS/WSS tunnel and applies PhoneCommitCoordinator revocation.",
                false,
            ))
            .child(card_section(
                "desktop-remote-toggle-card",
                "Loopback listener",
                Some("Opt-in P4 user-owned tunnel (P5 relay deferred).".into()),
                CardVariant::Default,
                CardSize::Sm,
                view()
                    .gap_3()
                    .child(setting_switch(
                        "desktop-remote-enable-switch",
                        "Enable 127.0.0.1 remote listener",
                        move || store.read(|s| s.pairing.listener_enabled),
                        false,
                        move |checked: &bool| store.set_remote_listener_enabled(*checked),
                    ))
                    .child(field_group_input(
                        "desktop-remote-tunnel-input",
                        "Tunnel URL (HTTPS/WSS)",
                        "https://your-tunnel.example",
                        Some("User-owned tunnel endpoint embedded in the pairing QR."),
                        true,
                        move || Some(store.read(|s| s.pairing.tunnel_url.clone())),
                        false,
                        move |value: &SharedString| store.set_remote_tunnel_url(value.clone()),
                    )),
            ))
            .child(when(
                move || store.read(|s| s.pairing.listener_enabled),
                move || {
                    card_section(
                        "desktop-pairing-qr-card",
                        "Pairing QR & URI",
                        Some("429 scanner noise never consumes or invalidates the active QR.".into()),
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
                                    .label("Pairing QR payload")
                                    .child(body_text(move || {
                                        if store.read(|s| s.pairing.pairing_uri.is_some()) {
                                            SharedString::from("QR Pairing Ready")
                                        } else {
                                            SharedString::from(
                                                "Single-use QR redeemed or waiting for HTTPS tunnel URL",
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
                                            SharedString::from(format!(
                                                "Bind {} · expires in {}s",
                                                s.pairing.bind_addr, s.pairing.qr_expires_in_secs
                                            ))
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
                                        "Copy pairing URI",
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
                                                toast_info("Pairing URI copied");
                                            });
                                        },
                                    ))
                                    .child(action_button(
                                        "desktop-new-pairing-qr-btn",
                                        "New pairing QR",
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
                "Active paired phones",
                Some("Revocation persists outside snapshot backups with 0600 mode.".into()),
                CardVariant::Default,
                CardSize::Sm,
                dynamic(move || {
                    let phones = paired_phones.get();
                    untracked(move || {
                        if phones.is_empty() {
                            return caption_text("No paired phones yet.").into_element();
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
                                            "Revoked",
                                            BadgeVariant::Destructive,
                                        )
                                        .into_element()
                                    } else {
                                        action_button(
                                            "desktop-revoke-phone-btn",
                                            "Revoke",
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
