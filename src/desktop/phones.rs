//! The phone page: the code to scan, how a phone gets here, and the phones already paired.

use nsh_core::prelude::*;
use nsh_design::{BadgeVariant, toast_error};

use super::settings::{list_or_empty, trouble};
use crate::store::{BokiStore, PairedPhone, RelayUiState};
use crate::trf;
use crate::ui::{
    MenuAction, badge_text, caption, confirm, copy_btn, form_dialog, form_field, heading,
    icon_tile, notice, page, primary_btn, qr_code, quiet_btn, row, row_menu, row_text, rows, say,
    section, text_input, toggle, tr,
};

const QR_SIDE_PT: f32 = 200.0;

pub fn phones_page(store: BokiStore) -> impl IntoElement {
    // A phone can get here, so there is something to pair with.
    let reachable = computed(move || {
        store.read(|s| {
            s.pairing.listener_enabled
                || matches!(s.relay_state, RelayUiState::Connected { .. })
                || s.pairing.pairing_uri.is_some()
        })
    });
    page(
        "desktop-remote-panel",
        "nav.remote",
        view(),
        view()
            .app_class("gap-8")
            .child(trouble(store))
            .child(when(move || reachable.get(), move || pairing_panel(store)))
            .child(section("phones.reach", ways(store)))
            .child(section("phones.list", phones(store))),
    )
}

fn pairing_panel(store: BokiStore) -> impl IntoElement {
    let code = computed(move || store.read(|s| s.pairing.pairing_uri.clone()));
    let has_code = computed(move || code.with(Option::is_some));
    view()
        .test_id("desktop-pairing-qr-card")
        .app_class("flex-row flex-wrap items-center gap-6")
        .child(qr_code("desktop-pairing-qr", code, QR_SIDE_PT))
        .child(
            view()
                .app_class("min-w-48 flex-1 gap-4")
                .child(
                    view()
                        .app_class("gap-1")
                        .child(heading(move || {
                            tr(if has_code.get() {
                                "phones.scan"
                            } else {
                                "phones.pair"
                            })
                        }))
                        .child(caption(move || {
                            if has_code.get() {
                                let minutes =
                                    store.read(|s| s.pairing.qr_expires_in_secs.div_ceil(60));
                                trf!("phones.expires", minutes = minutes)
                            } else {
                                tr("phones.noCode")
                            }
                        })),
                )
                .child(
                    view()
                        .app_class("flex-row flex-wrap items-center gap-2")
                        .child(when(
                            move || has_code.get(),
                            move || {
                                copy_btn("desktop-copy-pairing-uri", "phones.copy", move || {
                                    code.get_untracked()
                                })
                            },
                        ))
                        .child(quiet_btn(
                            "desktop-new-pairing-qr-btn",
                            move || tr("phones.new"),
                            false,
                            move || {
                                if let Err(err) = store.mint_new_pairing_qr() {
                                    toast_error(say(&err));
                                }
                            },
                        )),
                ),
        )
}

/// An address being typed: nothing changes until it is saved.
#[derive(Clone, Copy)]
struct AddressForm {
    open: Signal<bool>,
    value: Signal<SharedString>,
}

impl AddressForm {
    fn new() -> Self {
        Self {
            open: signal(false),
            value: signal(SharedString::default()),
        }
    }

    fn edit(self, current: SharedString) {
        self.value.set(current);
        self.open.set(true);
    }

    fn trimmed(self) -> SharedString {
        self.value
            .with_untracked(|v| SharedString::from(v.trim().to_owned()))
    }
}

/// The ⋯ menu of a way in: its address.
fn address_menu(
    test_id: &'static str,
    item_test_id: &'static str,
    title: &'static str,
    edit: impl Fn() + 'static,
) -> impl IntoElement {
    row_menu(
        test_id,
        move || SharedString::from(format!("{} {}", tr("action.more"), tr(title))),
        vec![MenuAction::new(
            item_test_id,
            "phones.address",
            "pencil",
            edit,
        )],
    )
}

/// An address without what every address starts with.
fn bare(url: &str) -> SharedString {
    SharedString::from(
        url.split_once("://")
            .map_or(url, |(_, rest)| rest)
            .to_owned(),
    )
}

fn ways(store: BokiStore) -> impl IntoElement {
    let relay = AddressForm::new();
    let lan = AddressForm::new();
    let own = AddressForm::new();
    view()
        .child(
            rows()
                .child(relay_row(store, relay))
                .child(lan_row(store, lan))
                .child(own_row(store, own)),
        )
        .child(form_dialog(
            "desktop-relay-dialog",
            "phones.relay",
            relay.open,
            ("desktop-relay-save-btn", "action.save"),
            move || relay.value.with(|v| v.trim().is_empty()),
            move || {
                store.set_relay_url(relay.trimmed());
                store.set_relay_enabled(true);
            },
            form_field(
                "phones.relayAddress",
                text_input(
                    "desktop-remote-relay-input",
                    "phones.relayAddress",
                    "https://",
                    true,
                    relay.value,
                ),
            ),
        ))
        .child(form_dialog(
            "desktop-lan-dialog",
            "phones.lan",
            lan.open,
            ("desktop-lan-save-btn", "action.save"),
            false,
            move || store.set_manual_tailnet_addr(lan.trimmed()),
            form_field(
                "phones.lanAddress",
                text_input(
                    "desktop-tailnet-addr-input",
                    "phones.lanAddress",
                    "100.64.0.1",
                    true,
                    lan.value,
                ),
            ),
        ))
        .child(form_dialog(
            "desktop-tunnel-dialog",
            "phones.tunnel",
            own.open,
            ("desktop-tunnel-save-btn", "action.save"),
            move || own.value.with(|v| v.trim().is_empty()),
            move || store.set_remote_tunnel_url(own.trimmed()),
            form_field(
                "phones.tunnelAddress",
                text_input(
                    "desktop-remote-tunnel-input",
                    "phones.tunnelAddress",
                    "https://",
                    true,
                    own.value,
                ),
            ),
        ))
}

fn relay_row(store: BokiStore, form: AddressForm) -> impl IntoElement {
    let state = computed(move || store.read(|s| s.relay_state.clone()));
    let superseded = computed(move || state.with(|s| *s == RelayUiState::Superseded));
    let edit = move || form.edit(store.read_untracked(|s| s.relay_url.clone()));
    view()
        .test_id("desktop-relay-card")
        .child(
            row()
                .child(icon_tile("globe"))
                .child(
                    view()
                        .test_id("desktop-relay-status-badge")
                        .app_class("min-w-0 flex-1 flex-row")
                        .child(row_text(
                            move || tr("phones.relay"),
                            move || {
                                state.with(|state| match state {
                                    RelayUiState::Disabled => tr("phones.off"),
                                    RelayUiState::Connecting => tr("phones.connecting"),
                                    RelayUiState::Connected { .. } => tr("phones.connected"),
                                    RelayUiState::Superseded => tr("phones.offline"),
                                    RelayUiState::Offline { reason } if reason.is_empty() => {
                                        tr("phones.offline")
                                    }
                                    RelayUiState::Offline { reason } => SharedString::from(
                                        format!("{}\n{}", tr("phones.offline"), say(reason)),
                                    ),
                                })
                            },
                        )),
                )
                .child(when(
                    move || store.read(|s| !s.relay_url.is_empty()),
                    move || {
                        address_menu(
                            "desktop-relay-menu",
                            "desktop-relay-address-btn",
                            "phones.relay",
                            edit,
                        )
                    },
                ))
                .child(toggle(
                    "desktop-remote-relay-switch",
                    "phones.relay",
                    move || store.read(|s| s.relay_enabled),
                    false,
                    move |on| {
                        if on && store.read_untracked(|s| s.relay_url.trim().is_empty()) {
                            edit();
                        } else {
                            store.set_relay_enabled(on);
                        }
                    },
                )),
        )
        .child(when(
            move || superseded.get(),
            move || {
                view().app_class("pb-3").child(notice(
                    "desktop-relay-superseded-banner",
                    "monitor-smartphone",
                    false,
                    move || tr("phones.superseded"),
                    primary_btn(
                        "desktop-remote-resume-relay-btn",
                        move || tr("phones.resume"),
                        false,
                        move || store.resume_relay(),
                    ),
                ))
            },
        ))
}

fn lan_row(store: BokiStore, form: AddressForm) -> impl IntoElement {
    row()
        .test_id("desktop-lan-direct-card")
        .child(icon_tile("wifi"))
        .child(row_text(
            move || tr("phones.lan"),
            move || {
                store.read(|s| {
                    if !s.lan_direct_enabled {
                        tr("phones.off")
                    } else if s.manual_tailnet_addr.is_empty() {
                        tr("phones.on")
                    } else {
                        bare(&s.manual_tailnet_addr)
                    }
                })
            },
        ))
        .child(when(
            move || store.read(|s| s.lan_direct_enabled),
            move || {
                address_menu(
                    "desktop-lan-menu",
                    "desktop-lan-address-btn",
                    "phones.lan",
                    move || form.edit(store.read_untracked(|s| s.manual_tailnet_addr.clone())),
                )
            },
        ))
        .child(toggle(
            "desktop-lan-direct-switch",
            "phones.lan",
            move || store.read(|s| s.lan_direct_enabled),
            false,
            move |on| store.set_lan_direct_enabled(on),
        ))
}

/// The local address exists only while this is on, and a tunnel has to be pointed at it before it
/// has an address of its own, so the switch comes first and the address after.
fn own_row(store: BokiStore, form: AddressForm) -> impl IntoElement {
    let on = computed(move || store.read(|s| s.pairing.listener_enabled));
    let has_address = computed(move || store.read(|s| !s.pairing.tunnel_url.trim().is_empty()));
    let edit = move || form.edit(store.read_untracked(|s| s.pairing.tunnel_url.clone()));
    row()
        .test_id("desktop-remote-toggle-card")
        .child(icon_tile("link"))
        .child(row_text(
            move || tr("phones.tunnel"),
            move || {
                store.read(|s| {
                    if !s.pairing.listener_enabled {
                        return tr("phones.off");
                    }
                    let local = trf!("phones.tunnelLocal", addr = s.pairing.bind_addr);
                    if s.pairing.tunnel_url.trim().is_empty() {
                        local
                    } else {
                        SharedString::from(format!("{}\n{local}", bare(&s.pairing.tunnel_url)))
                    }
                })
            },
        ))
        .child(when(
            move || on.get() && !has_address.get(),
            move || {
                quiet_btn(
                    "desktop-tunnel-address-add-btn",
                    move || tr("phones.addAddress"),
                    false,
                    edit,
                )
            },
        ))
        .child(when(
            move || has_address.get(),
            move || {
                address_menu(
                    "desktop-tunnel-menu",
                    "desktop-tunnel-address-btn",
                    "phones.tunnel",
                    edit,
                )
            },
        ))
        .child(toggle(
            "desktop-remote-enable-switch",
            "phones.tunnel",
            on,
            false,
            move |next| store.set_remote_listener_enabled(next),
        ))
}

fn phones(store: BokiStore) -> impl IntoElement {
    let phones = computed(move || store.read(|s| s.paired_phones.clone()));
    view()
        .test_id("desktop-paired-phones-card")
        .child(list_or_empty(
            phones,
            move |phone| phone_row(store, phone),
            || caption(move || tr("phones.empty")),
        ))
}

fn phone_row(store: BokiStore, phone: PairedPhone) -> impl IntoElement {
    let row = row()
        .child(icon_tile("smartphone"))
        .child(row_text(phone.device_name.clone(), ""));
    if phone.revoked {
        return row.child(badge_text(
            "desktop-phone-revoked-chip",
            BadgeVariant::Secondary,
            move || tr("phones.revoked"),
        ));
    }
    row.child(quiet_btn(
        "desktop-revoke-phone-btn",
        move || tr("phones.revoke"),
        false,
        move || {
            let id = phone.phone_id.clone();
            confirm(
                trf!("phones.revokeAsk", name = phone.device_name),
                Some(tr("phones.revokeNote")),
                tr("phones.revoke"),
                move || store.revoke_phone(&id),
            );
        },
    ))
}
