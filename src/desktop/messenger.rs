use super::settings::blank;
use crate::bridge::DEFAULT_BOT_ID;
use crate::messenger::{Command, State, roster};
use crate::store::BokiStore;
use crate::ui::{
    Pick, StatusLook, copy_btn, label, may_open, mono, open_link, pick_btn, primary_btn, qr_code,
    quiet_btn, row, row_state, row_text, rows, secret_input, section, text_input, tr,
};
use byok_channels::chat::App;
use nsh_core::prelude::*;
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
        "key_store" => (StatusLook::ATTENTION, "messaging.locked"),
        "bridge_unavailable" => (StatusLook::ATTENTION, "chatLink.install"),
        "bot_unavailable" => (StatusLook::ATTENTION, "chatLink.unavailable"),
        _ => (StatusLook::ATTENTION, "chatLink.failed"),
    };
    (look, tr(key))
}

pub(super) fn panel(store: BokiStore) -> impl IntoElement {
    let selected = signal(App::Local);
    let picked = signal(std::collections::BTreeMap::<&'static str, String>::new());
    let bots = computed(move || store.read(|s| roster(&s.board.agents)));
    let current = computed(move || {
        store.read(|s| {
            s.messengers
                .get(selected.get().platform())
                .cloned()
                .unwrap_or_default()
        })
    });
    section(
        "chatLink.title",
        rows()
            .test_id("messenger-panel")
            .child(dynamic(move || {
                let app = selected.get();
                let choices = App::ALL
                    .into_iter()
                    .filter(|a| a.supported())
                    .map(|a| Pick::choice(name(a), a == app, move || selected.set(a)))
                    .collect();
                let s = current.get();
                let (look, detail) = status(&s);
                row()
                    .child(row_state(
                        move || tr("accounts.service"),
                        move || look,
                        detail,
                    ))
                    .child(pick_btn("messenger-platform", false, name(app), choices))
            }))
            .child(dynamic(move || {
                let app = selected.get();
                let s = current.get();
                if s.status.is_empty() {
                    let id = picked
                        .with(|by_app| by_app.get(app.platform()).cloned())
                        .unwrap_or_else(|| DEFAULT_BOT_ID.into());
                    let available = bots.get();
                    let binding = available.iter().find(|(bot, _)| bot == &id).cloned();
                    let label = binding.as_ref().map_or_else(
                        || tr("bots.choose"),
                        |(_, name)| SharedString::from(name.clone()),
                    );
                    let choices = available
                        .into_iter()
                        .map(|(bot, name)| {
                            Pick::choice(name, bot == id, move || {
                                picked.update(|by_app| {
                                    by_app.insert(app.platform(), bot.clone());
                                })
                            })
                        })
                        .collect();
                    return row()
                        .child(row_text(
                            move || tr("chatLink.bot"),
                            move || tr("chatLink.private"),
                        ))
                        .child(pick_btn("messenger-bot", false, label, choices))
                        .child(primary_btn(
                            "messenger-bind",
                            move || tr("chatLink.setup"),
                            binding.is_none(),
                            move || store.messenger(app, Command::Guide(id.clone())),
                        ))
                        .into_element();
                }
                let saved = s.saved;
                let binding = store
                    .read(|st| {
                        st.board
                            .agents
                            .iter()
                            .find(|a| a.id == s.bot)
                            .map(|a| a.name.clone())
                    })
                    .unwrap_or_else(|| s.bot.clone());
                let identity = s.account.clone().unwrap_or_default();
                let mut card = view().child(
                    row()
                        .test_id("messenger-bound")
                        .child(row_text(
                            SharedString::from(binding),
                            SharedString::from(identity),
                        ))
                        .child(saved.then(|| {
                            quiet_btn(
                                "messenger-retry",
                                move || tr("action.retry"),
                                false,
                                move || store.messenger(app, Command::Retry),
                            )
                            .into_element()
                        }))
                        .child(quiet_btn(
                            "messenger-remove",
                            move || {
                                tr(if saved {
                                    "chatLink.disconnect"
                                } else {
                                    "action.cancel"
                                })
                            },
                            false,
                            move || {
                                store.messenger(app, Command::Disconnect);
                                picked.update(|by_app| {
                                    by_app.remove(app.platform());
                                });
                            },
                        )),
                );
                if s.status == "guide" {
                    card = card.child(guide(store, app, &s));
                }
                if let Some(value) = s.progress["qrContent"].as_str() {
                    let value = SharedString::from(value.to_owned());
                    card = card.child(row().child(label(move || tr("messaging.scan"))).child(
                        qr_code("messenger-qr", computed(move || Some(value.clone())), 180.),
                    ));
                }
                match s.progress["kind"].as_str() {
                    Some("scanned") => {
                        card = card.child(row().child(label(move || tr("messaging.confirm"))))
                    }
                    Some("awaiting_approval") => {
                        card = card.child(row().child(label(move || tr("chatLink.wait"))))
                    }
                    Some("needs_code") => card = card.child(compose(store, app, true)),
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
                if s.owner.is_some() && s.status == "connected" {
                    card = card.child(row().child(label(|| tr("chatLink.switch"))));
                    if app == App::Local {
                        card = card.child(compose(store, app, false));
                    }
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
                        card = card.child(super::messaging::delivery_row(store, delivery, false));
                    }
                    if let Some(last) = s.last {
                        let key = if last == "not_received" {
                            "chatLink.failed"
                        } else {
                            "chatLink.received"
                        };
                        card = card.child(row().child(label(move || tr(key))));
                    }
                    if let Some(text) = s.answer {
                        card = card.child(row().child(label(SharedString::from(text))));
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
                                    move || {
                                        store.messenger(app, Command::Room(address.clone(), true))
                                    },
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
                                    move || {
                                        store.messenger(app, Command::Room(address.clone(), false))
                                    },
                                )),
                        );
                    }
                }
                card.into_element()
            })),
    )
}

fn compose(store: BokiStore, app: App, code: bool) -> impl IntoElement {
    let text = signal(SharedString::default());
    let field = if code {
        secret_input("messenger-code", "chatLink.code", text).into_element()
    } else {
        text_input(
            "messenger-post",
            "chatLink.test",
            "chatLink.test",
            false,
            text,
        )
        .into_element()
    };
    row()
        .child(view().app_class("min-w-0 flex-1").child(field))
        .child(quiet_btn(
            "messenger-send",
            move || tr("chat.send"),
            move || blank(text),
            move || {
                let value = text.get_untracked().trim().to_owned();
                text.set(SharedString::default());
                store.messenger(
                    app,
                    if code {
                        Command::Code(value)
                    } else {
                        Command::Post(value)
                    },
                );
            },
        ))
}

fn guide(store: BokiStore, app: App, s: &State) -> impl IntoElement {
    let method = &s.guide["method"];
    let qr = method["kind"] == "qr";
    let mut form = view();
    if qr {
        form = form.child(row().child(primary_btn(
            "messenger-scan",
            move || tr("messaging.scan"),
            false,
            move || store.messenger(app, Command::Start(None)),
        )));
    }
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
