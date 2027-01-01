use super::settings::blank;
use crate::messenger::{Command, State};
use crate::store::BokiStore;
use crate::ui::{
    StatusLook, copy_btn, label, may_open, mono, open_link, primary_btn, qr_code, quiet_btn, row,
    row_state, row_text, rows, secret_input, text_input, tr,
};
use crate::wechat::State as Wechat;
use byok_channels::chat::App;
use nsh_core::prelude::*;
use nsh_design::{TabsValue, tabs, tabs_content, tabs_list, tabs_trigger};
use serde_json::Value;

fn name(app: App) -> SharedString {
    match app {
        App::Local => tr("chatLink.local"),
        App::Feishu => tr("messaging.feishu"),
        App::DingTalk => tr("messaging.dingtalk"),
        App::WeCom => tr("messaging.wecom"),
        App::WeChat => tr("messaging.wechat"),
        App::Qq => "QQ".into(),
        App::Slack => "Slack".into(),
        App::Telegram => "Telegram".into(),
        App::Discord => "Discord".into(),
        App::IMessage => "iMessage".into(),
    }
}
fn status(s: &State) -> (StatusLook, SharedString) {
    let (look, key) = match s.status.as_str() {
        "" => (StatusLook::QUIET, "chatLink.off"),
        "guide" => (StatusLook::QUIET, "chatLink.setup"),
        "connecting" | "reconnecting" => (StatusLook::BUSY, "chatLink.connecting"),
        "connected" if s.owner.is_some() => (StatusLook::GOOD, "phones.connected"),
        "connected" | "claim" => (StatusLook::ATTENTION, "chatLink.claim"),
        "awaiting_approval" => (StatusLook::ATTENTION, "chatLink.wait"),
        crate::messenger::VAULT | crate::messenger::LOCKED => {
            (StatusLook::ATTENTION, "messaging.locked")
        }
        "bridge_unavailable" => (StatusLook::ATTENTION, "chatLink.install"),
        "bot_unavailable" => (StatusLook::ATTENTION, "chatLink.unavailable"),
        _ => (StatusLook::ATTENTION, "chatLink.failed"),
    };
    (look, tr(key))
}

pub(super) fn panel(store: BokiStore) -> impl IntoElement {
    let selected = signal(SharedString::from(App::WeChat.platform()));
    let apps = [
        App::WeChat,
        App::Feishu,
        App::DingTalk,
        App::WeCom,
        App::Qq,
        App::Slack,
        App::Discord,
        App::Telegram,
        App::IMessage,
    ];
    let supported = || apps.into_iter().filter(|app| app.supported());
    let strip = tabs_list()
        .accessibility_label(move || Some(tr("chatLink.title")))
        .children(supported().map(|app| {
            tabs_trigger()
                .test_id(&format!("messaging-tab-{}", app.platform()))
                .value(app.platform())
                .child(text(move || name(app)))
        }));
    tabs()
        .test_id("messenger-panel")
        .app_class("gap-4")
        .value(move || TabsValue::from(selected.get()))
        .on_value_change(move |next: &SharedString| selected.set(next.clone()))
        .child(scroll().horizontal().app_class("w-full").child(strip))
        .children(supported().map(|app| {
            tabs_content()
                .value(app.platform())
                .child(connection(store, app))
        }))
}

fn connection(store: BokiStore, app: App) -> impl IntoElement {
    let current = computed(move || {
        store.read(|st| {
            st.messengers
                .get(app.platform())
                .cloned()
                .unwrap_or_default()
        })
    });
    rows().child(dynamic(move || {
        let s = current.get();
        if app == App::WeChat && s.status.is_empty() {
            let old = store.read(|st| st.wechat.clone());
            if old != Wechat::Off {
                return super::messaging::personal_connection(store, old).into_element();
            }
        }
        let (look, detail) = status(&s);
        let connected = s.owner.is_some() && s.status == "connected";
        let saved = s.saved;
        let title = if connected {
            let bot = store.read(|st| {
                st.board
                    .agents
                    .iter()
                    .find(|a| a.id == s.bot)
                    .map(|a| a.name.clone())
            });
            bot.map_or_else(
                || name(app),
                |bot| SharedString::from(format!("{} · {}", name(app), bot)),
            )
        } else {
            name(app)
        };
        let main = row()
            .test_id("messenger-bound")
            .child(row_state(title, move || look, detail));
        if s.status.is_empty() {
            return main
                .child(primary_btn(
                    "messenger-connect",
                    move || tr("apps.connect"),
                    false,
                    move || store.messenger(app, Command::Connect),
                ))
                .into_element();
        }
        let retry = s.needs_vault()
            || (saved
                && look == StatusLook::ATTENTION
                && s.claim.is_none()
                && s.status != "awaiting_approval");
        let main = main.child(retry.then(|| {
            quiet_btn(
                "messenger-retry",
                move || tr("action.retry"),
                false,
                move || store.messenger(app, Command::Retry),
            )
            .into_element()
        }));
        if s.needs_vault() {
            #[cfg(target_os = "macos")]
            let main = main.child((s.status == crate::messenger::LOCKED).then(|| {
                primary_btn(
                    "messenger-authorize",
                    move || tr("stopped.allow"),
                    false,
                    move || store.messenger(app, Command::Authorize),
                )
                .into_element()
            }));
            return main.into_element();
        }
        let mut card = view().child(main.child(quiet_btn(
            "messenger-remove",
            move || tr(if saved { "mcp.remove" } else { "action.cancel" }),
            false,
            move || {
                store.messenger(
                    app,
                    if saved {
                        Command::Disconnect
                    } else {
                        Command::Cancel
                    },
                )
            },
        )));
        if s.status == "guide" {
            card = card.child(guide(store, app, &s));
        }
        if let Some(value) = s.progress["qrContent"].as_str() {
            let value = SharedString::from(value.to_owned());
            card = card.child(
                row()
                    .child(label(move || tr("messaging.scan")))
                    .child(qr_code(
                        "messenger-qr",
                        computed(move || Some(value.clone())),
                        180.,
                    )),
            );
        }
        if !saved
            && s.status != "guide"
            && s.guide["manual"]
                .as_array()
                .is_some_and(|fields| !fields.is_empty())
        {
            card = card.child(row().child(quiet_btn(
                "messenger-manual",
                move || tr("chatLink.manual"),
                false,
                move || store.messenger(app, Command::Guide),
            )));
        }
        match s.progress["kind"].as_str() {
            Some("scanned") => {
                card = card.child(row().child(label(move || tr("messaging.confirm"))))
            }
            Some("awaiting_approval") => {
                card = card.child(row().child(label(move || tr("chatLink.wait"))))
            }
            Some("needs_code") => card = card.child(code_input(store, app)),
            _ => {}
        }
        if let Some(code) = s.claim {
            card = card.child(
                row()
                    .child(row_text(
                        move || tr("chatLink.claim"),
                        move || tr("chatLink.expires"),
                    ))
                    .child(mono(SharedString::from(code))),
            );
        }
        if connected {
            card = card.child(row().child(label(|| tr("chatLink.switch"))));
        }
        card.into_element()
    }))
}

pub(super) fn access(store: BokiStore) -> impl IntoElement {
    let selected = computed(move || store.read(|st| st.messengers.clone()));
    dynamic(move || {
        let states = selected.get();
        let mut sections = view().app_class("gap-4");
        for app in App::ALL {
            if let Some(s) = states.get(app.platform()).cloned()
                && s.owner.is_some()
                && s.status == "connected"
            {
                let mut card = rows();
                let mut visible = !s.rooms.is_empty() || !s.pending.is_empty();
                for delivery in store.read(|st| {
                    std::iter::once(&s.bot)
                        .chain(s.rooms.values())
                        .flat_map(|bot| {
                            st.board
                                .automation
                                .deliveries
                                .get(bot)
                                .into_iter()
                                .flatten()
                        })
                        .filter(|row| row.platform == app.platform())
                        .take(4)
                        .cloned()
                        .collect::<Vec<_>>()
                }) {
                    // A reply with unknown status needs explicit review. Do not reroute it to a push target.
                    visible = true;
                    card = card.child(super::messaging::delivery_row(store, delivery, false));
                }
                for (address, room) in s.pending {
                    card = card.child(
                        row()
                            .child(row_text(SharedString::from(room), move || {
                                tr("chatLink.groupInfo")
                            }))
                            .child(quiet_btn(
                                "messenger-allow-room",
                                move || tr("chatLink.allow"),
                                false,
                                move || store.messenger(app, Command::Room(address.clone(), true)),
                            )),
                    );
                }
                for (address, bot) in s.rooms {
                    let title = store
                        .read(|st| {
                            st.board
                                .agents
                                .iter()
                                .find(|a| a.id == bot)
                                .map(|a| a.name.clone())
                        })
                        .unwrap_or(bot);
                    card = card.child(
                        row()
                            .child(row_text(SharedString::from(title), move || {
                                tr("chatLink.group")
                            }))
                            .child(quiet_btn(
                                "messenger-revoke-room",
                                move || tr("chatLink.revoke"),
                                false,
                                move || store.messenger(app, Command::Room(address.clone(), false)),
                            )),
                    );
                }
                if visible {
                    sections = sections.child(view().child(label(move || name(app))).child(card));
                }
            }
        }
        sections
    })
}

fn code_input(store: BokiStore, app: App) -> impl IntoElement {
    let text = signal(SharedString::default());
    row()
        .child(view().app_class("min-w-0 flex-1").child(secret_input(
            "messenger-code",
            "chatLink.code",
            text,
        )))
        .child(primary_btn(
            "messenger-confirm",
            move || tr("apps.connect"),
            move || blank(text),
            move || {
                let value = text.get_untracked().trim().to_owned();
                text.set(SharedString::default());
                store.messenger(app, Command::Code(value));
            },
        ))
}

fn guide(store: BokiStore, app: App, s: &State) -> impl IntoElement {
    let method = &s.guide["method"];
    let qr = method["kind"] == "qr";
    let mut form = view();
    let fields = if qr {
        &s.guide["manual"]
    } else {
        &method["fields"]
    };
    if let Some(url) = s.guide["url"]
        .as_str()
        .or_else(|| method["setupUrl"].as_str())
    {
        let link = SharedString::from(
            url.replace("__MINGLE_AGENT_NAME__", "Boki")
                .replace("__MINGLE_AGENT_HANDLE__", "boki"),
        );
        let copied = link.clone();
        if may_open(&link) {
            form = form.child(
                row()
                    .child(open_link("messenger-open", "login.open", link))
                    .child(copy_btn("messenger-link", "login.copyLink", move || {
                        Some(copied.clone())
                    })),
            );
        }
    }
    if let Some(actions) = s.guide["actions"].as_array() {
        let mut line = row().child(quiet_btn(
            "messenger-check",
            move || tr("apps.check"),
            false,
            move || store.messenger(app, Command::Setup(None)),
        ));
        for action in actions.iter().filter_map(Value::as_str) {
            let key = match action {
                "open_messages" => "chatLink.messages",
                "open_full_disk_access" => "chatLink.disk",
                "open_automation" => "chatLink.automation",
                "reveal_app" => "chatLink.reveal",
                "allow_automation" => "chatLink.permission",
                _ => continue,
            };
            let action = action.to_owned();
            line = line.child(quiet_btn(
                "messenger-setup",
                move || tr(key),
                false,
                move || store.messenger(app, Command::Setup(Some(action.clone()))),
            ));
        }
        form = form.child(line);
        if let Some(checks) = s.setup["checks"].as_array() {
            for check in checks {
                let title = check["id"].as_str().unwrap_or_default().to_owned();
                let key = if check["state"] == "ok" {
                    "phones.connected"
                } else {
                    "chatLink.permission"
                };
                form =
                    form.child(row().child(row_text(SharedString::from(title), move || tr(key))));
            }
        }
    }
    if let Some(fields) = fields.as_array() {
        let mut parts = Vec::new();
        for (index, field) in fields.iter().enumerate() {
            let Some(key) = field["key"].as_str() else {
                return form;
            };
            let id = if index == 0 {
                "messenger-field-one"
            } else {
                "messenger-field-two"
            };
            let input = signal(SharedString::default());
            let title = key.to_owned();
            let control = if field["secret"] == true {
                secret_input(id, "messaging.secret", input).into_element()
            } else {
                text_input(id, "chatLink.account", "chatLink.account", true, input).into_element()
            };
            form = form.child(
                row()
                    .child(row_text(SharedString::from(title), SharedString::default()))
                    .child(control),
            );
            parts.push((key.to_owned(), input));
        }
        let required = parts.clone();
        form = form.child(row().child(quiet_btn(
            "messenger-connect",
            move || tr("apps.connect"),
            move || required.iter().any(|(_, value)| blank(*value)),
            move || {
                let values = parts
                    .iter()
                    .map(|(key, value)| {
                        let content = value.get_untracked().trim().to_owned();
                        value.set(SharedString::default());
                        (key.clone(), content)
                    })
                    .collect();
                store.messenger(app, Command::Start(Some(values)));
            },
        )));
    }
    form
}
