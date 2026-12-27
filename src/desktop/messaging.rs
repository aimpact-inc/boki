//! Settings → Messaging: a bot's answers sent on to where the owner reads messages, and the
//! owner's own WeChat.

use nsh_core::prelude::*;
use nsh_design::{ButtonVariant, spinner};

use super::bots::bot_pick;
use super::nav::board_busy;
use super::settings::list_or_empty;
use crate::board::messaging::{FeishuRoute, Robot, Service};
use crate::board::{BoardAction, Control, DeliveryRow};
use crate::connectors::{Provider, State as Link};
use crate::store::{BokiStore, DesktopTab};
use crate::ui::{
    btn, centered_panel, choice_input, empty, form_dialog, form_field, icon_tile, label, notice,
    page, primary_btn, qr_code, quiet_btn, row, row_text, rows, say, say_each, secret_input,
    section, section_with, text_input, tr, when_at,
};
use crate::wechat::{Command, State as Wechat};

fn manage(store: BokiStore, control: Control) {
    store.board_action(BoardAction::Manage(control));
}

pub fn messaging_page(store: BokiStore) -> impl IntoElement {
    let adding = signal(false);
    let (bot, pick) = bot_pick("messaging-bot", store, || {});
    let id = computed(move || bot.with(|b| b.as_ref().map(|b| b.id.clone())));
    let route = computed(move || {
        let id = id.get()?;
        store.read(|s| {
            s.board
                .automation
                .routes
                .get(&id)
                .map(|r| SharedString::from(crate::board::messaging::label(r)))
        })
    });
    let sent = computed(move || {
        id.get()
            .and_then(|id| store.read(|s| s.board.automation.deliveries.get(&id).cloned()))
            .unwrap_or_default()
    });
    let add = move || {
        primary_btn(
            "messaging-add",
            move || tr("messaging.add"),
            move || board_busy(store) || id.with(Option::is_none),
            move || adding.set(true),
        )
    };
    page(
        "settings-page-messaging",
        "nav.messaging",
        view(),
        view()
            .app_class("gap-8")
            .child(wechat(store))
            .child(section_with(
                "messaging.forward",
                pick,
                dynamic(move || match route.get() {
                    None => untracked(|| empty("send", "messaging.empty", add()).into_element()),
                    Some(route) => untracked(move || {
                        rows()
                            .child(
                                row()
                                    .child(icon_tile("send"))
                                    .child(row_text(say_each(&route), move || tr("phones.on")))
                                    .child(btn(
                                        "messaging-disable",
                                        move || tr("messaging.stop"),
                                        ButtonVariant::Outline,
                                        move || board_busy(store),
                                        move || {
                                            if let Some(bot) = id.get_untracked() {
                                                manage(
                                                    store,
                                                    Control::Feishu {
                                                        bot,
                                                        recipient: None,
                                                    },
                                                );
                                            }
                                        },
                                    )),
                            )
                            .into_element()
                    }),
                }),
            ))
            .child(when(
                move || sent.with(|s| !s.is_empty()),
                move || {
                    section(
                        "messaging.sent",
                        list_or_empty(
                            sent,
                            move |d| delivery_row(store, d, route.with_untracked(Option::is_some)),
                            view,
                        ),
                    )
                },
            ))
            .child(route_form(store, id, adding)),
    )
}

fn delivery_row(store: BokiStore, delivery: DeliveryRow, routed: bool) -> impl IntoElement {
    let id = delivery.id;
    let (state, at) = (delivery.state, delivery.at);
    row()
        .child(row_text(move || say(state), move || when_at(at)))
        .child((delivery.resend && routed).then(|| {
            quiet_btn(
                "messaging-resend",
                move || tr("messaging.resend"),
                move || board_busy(store),
                move || manage(store, Control::Resend(id.clone())),
            )
            .into_element()
        }))
}

/// Where a bot's answers go: Feishu through the account that is connected, or a robot of the
/// owner's.
fn route_form(store: BokiStore, bot: Memo<Option<String>>, open: Signal<bool>) -> impl IntoElement {
    let service = signal(SharedString::from("feishu"));
    let account = signal(SharedString::default());
    let secret = signal(SharedString::default());
    let recipient = signal(SharedString::default());
    let robot = computed(move || match service.get().as_ref() {
        "dingtalk" => Some(Service::DingTalk),
        "wecom" => Some(Service::WeCom),
        _ => None,
    });
    let feishu = computed(move || {
        store.read(|s| match s.connections.get(&Provider::Feishu) {
            Some(Link::Connected { account, profile }) => Some((account.clone(), profile.clone())),
            _ => None,
        })
    });
    effect(move || {
        let _ = (service.get(), open.get());
        for field in [account, secret, recipient] {
            field.set(SharedString::default());
        }
    });
    let blank = |value: Signal<SharedString>| value.with(|v| v.trim().is_empty());
    let services = [
        ("feishu", "messaging.feishu"),
        ("dingtalk", "messaging.dingtalk"),
        ("wecom", "messaging.wecom"),
    ];
    form_dialog(
        "messaging-dialog",
        "messaging.add",
        open,
        ("messaging-enable", "action.add"),
        move || {
            board_busy(store)
                || blank(recipient)
                || match robot.get() {
                    None => feishu.with(Option::is_none),
                    Some(_) => blank(account) || secret.with(|s| s.is_empty()),
                }
        },
        move || {
            let Some(bot) = bot.get_untracked() else {
                return;
            };
            let to = recipient.get_untracked().trim().to_owned();
            let control = match robot.get_untracked() {
                Some(service) => Control::Robot {
                    bot,
                    config: Robot {
                        service,
                        account: account.get_untracked().trim().to_owned(),
                        recipient: to,
                        secret: zeroize::Zeroizing::new(secret.get_untracked().to_string()),
                    },
                },
                None => {
                    let Some((owner, app_id)) = feishu.get_untracked() else {
                        return;
                    };
                    Control::Feishu {
                        bot,
                        recipient: Some(FeishuRoute {
                            owner,
                            app_id,
                            recipient: to,
                        }),
                    }
                }
            };
            manage(store, control);
        },
        view()
            .app_class("gap-4")
            .child(dynamic(move || {
                let options = services.map(|(id, key)| (id.into(), tr(key))).into();
                untracked(|| {
                    form_field(
                        "accounts.service",
                        choice_input("messaging-service", "accounts.service", options, service),
                    )
                    .into_element()
                })
            }))
            .child(dynamic(move || {
                let robot = robot.get();
                let linked = feishu.get();
                untracked(move || {
                    let fields = view().app_class("gap-4");
                    match (robot, linked) {
                        (None, None) => fields
                            .child(notice(
                                "messaging-needs-account",
                                "link-2",
                                false,
                                move || tr("messaging.connectFirst"),
                                quiet_btn(
                                    "messaging-connect-account",
                                    move || tr("apps.connect"),
                                    false,
                                    move || {
                                        open.set(false);
                                        store.set_desktop_tab(DesktopTab::Connections);
                                    },
                                ),
                            ))
                            .into_element(),
                        (None, Some((me, _))) => fields
                            .child(address(recipient, "messaging.openId"))
                            .child(view().app_class("flex-row").child(quiet_btn(
                                "messaging-use-account",
                                move || tr("messaging.toMe"),
                                false,
                                move || recipient.set(me.clone().into()),
                            )))
                            .into_element(),
                        (Some(service), _) => {
                            let (app, to) = match service {
                                Service::DingTalk => ("messaging.appKey", "messaging.staffId"),
                                Service::WeCom => ("messaging.botId", "messaging.chatId"),
                            };
                            fields
                                .child(form_field(
                                    app,
                                    text_input("messaging-account", app, "", true, account),
                                ))
                                .child(form_field(
                                    "messaging.secret",
                                    secret_input("messaging-secret", "messaging.secret", secret),
                                ))
                                .child(address(recipient, to))
                                .into_element()
                        }
                    }
                })
            })),
    )
}

fn address(value: Signal<SharedString>, title: &'static str) -> impl IntoElement {
    form_field(
        title,
        text_input("messaging-address", title, "", true, value),
    )
}

/// The owner's own WeChat: sign in by phone, then send notes to oneself.
fn wechat(store: BokiStore) -> impl IntoElement {
    let note = signal(SharedString::default());
    let state = computed(move || store.read(|s| s.wechat.clone()));
    // A sign-in nobody looks at any more ends.
    cleanup(move || {
        if store.read_untracked(|s| {
            matches!(
                s.wechat,
                Wechat::Starting | Wechat::Challenge(_) | Wechat::Scanned
            )
        }) {
            store.wechat(Command::Cancel);
        }
    });
    let locked = computed(move || store.read(|s| s.maintenance_lock.blocks_mutations()));
    let ask = move |id: &'static str, key: &'static str, command: fn() -> Command| {
        btn(
            id,
            move || tr(key),
            ButtonVariant::Outline,
            locked,
            move || store.wechat(command()),
        )
    };
    let line = |detail: Reactive<SharedString>, action: AnyElement| {
        rows()
            .child(
                row()
                    .child(icon_tile("message-circle"))
                    .child(row_text(move || tr("messaging.wechat"), detail))
                    .child(action),
            )
            .into_element()
    };
    let word = |key: &'static str| (move || tr(key)).into_reactive();
    let leave = move || {
        quiet_btn(
            "wechat-disconnect",
            move || tr("mcp.remove"),
            locked,
            move || {
                note.set(SharedString::default());
                store.wechat(Command::Disconnect);
            },
        )
    };
    view().test_id("wechat-section").child(dynamic(move || {
        let state = state.get();
        untracked(move || match state {
            Wechat::Off => line(
                word("messaging.wechatOff"),
                ask("wechat-connect", "apps.connect", || Command::Connect).into_element(),
            ),
            Wechat::Expired => line(
                word("accounts.signInNeeded"),
                ask("wechat-connect", "accounts.signIn", || Command::Connect).into_element(),
            ),
            Wechat::Starting | Wechat::Challenge(_) | Wechat::Scanned => {
                centered_panel("wechat-signin")
                    .child(match state {
                        Wechat::Challenge(code) => view()
                            .app_class("items-center gap-3")
                            .child(label(move || tr("messaging.scan")))
                            .child(qr_code(
                                "wechat-signin-qr",
                                computed(move || Some(SharedString::from(code.clone()))),
                                180.0,
                            ))
                            .into_element(),
                        Wechat::Scanned => label(move || tr("messaging.confirm")).into_element(),
                        _ => view()
                            .test_id("wechat-loading")
                            .child(spinner())
                            .into_element(),
                    })
                    .child(ask("wechat-signin-cancel", "action.cancel", || {
                        Command::Cancel
                    }))
                    .into_element()
            }
            Wechat::WaitingHello => line(word("messaging.hello"), leave().into_element()),
            Wechat::Locked | Wechat::Removing => {
                let actions = view().app_class("flex-row items-center gap-1");
                #[cfg(target_os = "macos")]
                let actions = actions.child(ask("wechat-authorize", "stopped.unlock", || {
                    Command::Authorize
                }));
                line(
                    word(if matches!(state, Wechat::Removing) {
                        "messaging.removing"
                    } else {
                        "messaging.locked"
                    }),
                    actions
                        .child(ask("wechat-unlock-retry", "action.retry", || {
                            Command::Retry
                        }))
                        .into_element(),
                )
            }
            Wechat::Problem(reason) => line(
                (move || say(reason)).into_reactive(),
                view()
                    .app_class("flex-row items-center gap-1")
                    .child(leave())
                    .child(ask("wechat-retry", "action.retry", || Command::Retry))
                    .into_element(),
            ),
            Wechat::Connected | Wechat::Sent | Wechat::Sending => {
                let sending = matches!(state, Wechat::Sending);
                view()
                    .app_class("gap-3")
                    .child(line(
                        word(match state {
                            Wechat::Sent => "messaging.wechatSent",
                            _ => "phones.connected",
                        }),
                        leave().into_element(),
                    ))
                    .child(
                        view()
                            .app_class("flex-row items-center gap-2")
                            .child(view().app_class("min-w-0 flex-1").child(text_input(
                                "wechat-message",
                                "messaging.note",
                                "messaging.note",
                                false,
                                note,
                            )))
                            .child(btn(
                                "wechat-send",
                                move || tr("chat.send"),
                                ButtonVariant::Outline,
                                move || {
                                    sending || locked.get() || note.with(|n| n.trim().is_empty())
                                },
                                move || {
                                    store.wechat(Command::Send(
                                        note.get_untracked().trim().to_owned(),
                                    ));
                                },
                            )),
                    )
                    .into_element()
            }
        })
    }))
}
