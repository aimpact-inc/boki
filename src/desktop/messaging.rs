//! Connect chat accounts here. Forwarding is a separate automation.
use nsh_core::prelude::*;
use nsh_design::{TabsValue, tabs, tabs_content, tabs_list, tabs_trigger};

use super::bots::{bot_at_hand, bot_pick};
use super::nav::board_busy;
use super::settings::{blank, clear, list_or_empty};
use crate::board::messaging::{FeishuRoute, Robot, Service};
use crate::board::{Agent, BoardAction, Control, DeliveryRow};
use crate::connectors::{Provider, State as Link};
use crate::store::{BokiStore, DesktopTab};
use crate::ui::{
    StatusLook, field_row, icon_tile, page, primary_btn, quiet_btn, row, row_state, row_text, rows,
    say, say_each, secret_input, section, text_input, tr, when_at,
};
use crate::wechat::{Command, State as Wechat};

fn manage(store: BokiStore, control: Control) {
    store.board_action(BoardAction::Manage(control));
}

/// Where a bot's answers can go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum To {
    Feishu,
    DingTalk,
    WeCom,
}

impl To {
    const ALL: [Self; 3] = [Self::Feishu, Self::DingTalk, Self::WeCom];

    const fn id(self) -> &'static str {
        match self {
            Self::Feishu => "feishu",
            Self::DingTalk => "dingtalk",
            Self::WeCom => "wecom",
        }
    }

    const fn title(self) -> &'static str {
        match self {
            Self::Feishu => "messaging.feishu",
            Self::DingTalk => "messaging.dingtalk",
            Self::WeCom => "messaging.wecom",
        }
    }

    const fn tab_id(self) -> &'static str {
        match self {
            Self::Feishu => "forward-tab-feishu",
            Self::DingTalk => "forward-tab-dingtalk",
            Self::WeCom => "forward-tab-wecom",
        }
    }

    /// The service that a route goes to, by the name it is kept under.
    fn of(platform: &str) -> Option<Self> {
        if platform == Service::DingTalk.name() {
            Some(Self::DingTalk)
        } else if platform == Service::WeCom.name() {
            Some(Self::WeCom)
        } else {
            (platform == Self::Feishu.id()).then_some(Self::Feishu)
        }
    }
}

/// Where the answers of the bot at hand go now.
#[derive(Clone, PartialEq)]
struct Route {
    to: Option<To>,
    /// The service and who gets them there.
    label: SharedString,
}

/// What the tabs of the services share.
#[derive(Clone, Copy)]
struct Page {
    store: BokiStore,
    bot: Memo<Option<Agent>>,
    picked: Signal<Option<String>>,
    route: Memo<Option<Route>>,
}

/// What is being filled in for one service. It lives with the page, so that a look at another tab
/// loses nothing.
#[derive(Clone, Copy)]
struct Fields {
    account: Signal<SharedString>,
    secret: Signal<SharedString>,
    recipient: Signal<SharedString>,
}

impl Fields {
    fn new() -> Self {
        Self {
            account: signal(SharedString::default()),
            secret: signal(SharedString::default()),
            recipient: signal(SharedString::default()),
        }
    }
}

pub fn messaging_page(store: BokiStore) -> impl IntoElement {
    page(
        "settings-page-messaging",
        "nav.messaging",
        view(),
        super::messenger::panel(store),
    )
}

pub(super) fn forwarding(store: BokiStore) -> impl IntoElement {
    let picked = signal(None);
    let bot = bot_at_hand(store, picked);
    let route = computed(move || {
        let id = bot.with(|b| b.as_ref().map(|b| b.id.clone()))?;
        store.read(|s| {
            s.board.automation.routes.get(&id).map(|r| Route {
                to: To::of(&r.platform),
                label: crate::board::messaging::label(r).into(),
            })
        })
    });
    let at = Page {
        store,
        bot,
        picked,
        route,
    };
    let sent = computed(move || {
        bot.with(|b| b.as_ref().map(|b| b.id.clone()))
            .and_then(|id| store.read(|s| s.board.automation.deliveries.get(&id).cloned()))
            .unwrap_or_default()
    });
    // It opens where something goes already.
    let tab = signal(SharedString::from(
        route
            .with_untracked(|r| r.as_ref().and_then(|r| r.to))
            .map_or(To::Feishu.id(), To::id),
    ));
    effect(move || untracked(|| store.check_connections([Provider::Feishu])));
    let trigger = |id: &'static str, test_id: &'static str, title: &'static str| {
        tabs_trigger()
            .test_id(test_id)
            .value(id)
            .child(text(move || tr(title)))
    };
    let mut services = tabs()
        .app_class("gap-6")
        .value(move || TabsValue::from(tab.get()))
        .on_value_change(move |next: &SharedString| tab.set(next.clone()))
        .child(
            tabs_list()
                .app_class("w-full")
                .accessibility_label(move || Some(tr("accounts.service")))
                .children(To::ALL.map(|to| trigger(to.id(), to.tab_id(), to.title()))),
        );
    for to in To::ALL {
        services = services.child(tabs_content().value(to.id()).child(forward(
            at,
            to,
            Fields::new(),
        )));
    }
    section(
        "messaging.forward",
        view().app_class("gap-4").child(services).child(when(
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
        )),
    )
}

/// The answers of a bot sent on to `to`: whose, and what the service needs to know for it.
fn forward(at: Page, to: To, fields: Fields) -> impl IntoElement {
    let Page {
        store, bot, route, ..
    } = at;
    let here = computed(move || route.with(|r| r.as_ref().is_some_and(|r| r.to == Some(to))));
    let feishu = computed(move || {
        store.read(|s| match s.connections.get(&Provider::Feishu) {
            Some(Link::Connected { account, profile }) => Some((account.clone(), profile.clone())),
            _ => None,
        })
    });
    effect(move || {
        if here.get() {
            clear(&[fields.account, fields.secret, fields.recipient]);
        }
    });
    let stop = move || {
        quiet_btn(
            "messaging-disable",
            || tr("messaging.stop"),
            move || board_busy(store),
            move || {
                if let Some(bot) = bot.with_untracked(|b| b.as_ref().map(|b| b.id.clone())) {
                    manage(
                        store,
                        Control::Feishu {
                            bot,
                            recipient: None,
                        },
                    );
                }
            },
        )
    };
    rows()
        .child(
            row()
                .child(icon_tile("send"))
                .child(row_state(
                    move || tr(to.title()),
                    move || {
                        if here.get() {
                            StatusLook::GOOD
                        } else {
                            StatusLook::QUIET
                        }
                    },
                    move || match route.get() {
                        Some(r) if r.to == Some(to) => say_each(&r.label),
                        _ => tr("messaging.empty"),
                    },
                ))
                .child(when(move || here.get(), stop)),
        )
        .child(
            row()
                .child(row_text(
                    move || tr("messaging.whose"),
                    SharedString::default(),
                ))
                .child(bot_pick("messaging-bot", store, bot, at.picked)),
        )
        .child(dynamic(move || {
            let (route, linked) = (route.get(), feishu.get());
            untracked(move || match route {
                Some(r) if r.to == Some(to) => view().into_element(),
                // A bot's answers go to one place at a time.
                Some(r) => row()
                    .child(row_text(
                        move || tr("messaging.elsewhere"),
                        move || say_each(&r.label),
                    ))
                    .child(stop())
                    .into_element(),
                None if to == To::Feishu && linked.is_none() => row()
                    .test_id("messaging-needs-account")
                    .child(row_text(
                        move || tr("messaging.connectFirst"),
                        SharedString::default(),
                    ))
                    .child(quiet_btn(
                        "messaging-connect-account",
                        move || tr("apps.connect"),
                        false,
                        move || store.set_desktop_tab(DesktopTab::Connections),
                    ))
                    .into_element(),
                None => needs(at, to, fields, linked).into_element(),
            })
        }))
}

/// What `to` needs to know, and the button that starts it.
fn needs(at: Page, to: To, fields: Fields, linked: Option<(String, String)>) -> impl IntoElement {
    let Page { store, bot, .. } = at;
    let Fields {
        account,
        secret,
        recipient,
    } = fields;
    let address = move |title: &'static str, hint: &'static str| {
        field_row(
            title,
            move || tr(hint),
            text_input("messaging-address", title, "", true, recipient),
        )
    };
    let robot = move |app: &'static str, place: &'static str| {
        view()
            .child(field_row(
                app,
                move || tr(place),
                text_input("messaging-account", app, "", true, account),
            ))
            .child(view().app_class("border-t border-border").child(field_row(
                "messaging.secret",
                SharedString::default(),
                secret_input("messaging-secret", "messaging.secret", secret),
            )))
    };
    let under = |child: AnyElement| view().app_class("border-t border-border").child(child);
    let me = linked.as_ref().map(|(me, _)| me.clone());
    let form = match to {
        To::Feishu => view().child(under(
            row()
                .child(row_text(
                    move || tr("messaging.openId"),
                    SharedString::default(),
                ))
                .child(quiet_btn(
                    "messaging-use-account",
                    move || tr("messaging.toMe"),
                    false,
                    move || recipient.set(me.clone().unwrap_or_default().into()),
                ))
                .child(view().app_class("w-72 max-w-full").child(text_input(
                    "messaging-address",
                    "messaging.openId",
                    "ou_",
                    true,
                    recipient,
                )))
                .into_element(),
        )),
        To::DingTalk => view()
            .child(under(
                robot("messaging.appKey", "messaging.appKeyAt").into_element(),
            ))
            .child(under(
                address("messaging.staffId", "messaging.staffIdAt").into_element(),
            )),
        To::WeCom => view()
            .child(under(
                robot("messaging.botId", "messaging.botIdAt").into_element(),
            ))
            .child(under(
                address("messaging.chatId", "messaging.chatIdAt").into_element(),
            )),
    };
    form.child(
        view()
            .app_class("flex-row justify-end border-t border-border px-4 py-3")
            .child(primary_btn(
                "messaging-enable",
                || tr("messaging.start"),
                move || {
                    board_busy(store)
                        || bot.with(Option::is_none)
                        || blank(recipient)
                        || (to != To::Feishu && (blank(account) || secret.with(|s| s.is_empty())))
                },
                move || {
                    let Some(bot) = bot.with_untracked(|b| b.as_ref().map(|b| b.id.clone())) else {
                        return;
                    };
                    let recipient = recipient.get_untracked().trim().to_owned();
                    let service = match to {
                        To::Feishu => {
                            let Some((owner, app_id)) = linked.clone() else {
                                return;
                            };
                            let route = FeishuRoute {
                                owner,
                                app_id,
                                recipient,
                            };
                            manage(
                                store,
                                Control::Feishu {
                                    bot,
                                    recipient: Some(route),
                                },
                            );
                            return;
                        }
                        To::DingTalk => Service::DingTalk,
                        To::WeCom => Service::WeCom,
                    };
                    let config = Robot {
                        service,
                        account: account.get_untracked().trim().to_owned(),
                        recipient,
                        secret: zeroize::Zeroizing::new(secret.get_untracked().to_string()),
                    };
                    clear(&[secret]);
                    manage(store, Control::Robot { bot, config });
                },
            )),
    )
}

pub(super) fn delivery_row(
    store: BokiStore,
    delivery: DeliveryRow,
    routed: bool,
) -> impl IntoElement {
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

/// The old personal connection can only send notes. It must release the WeChat account before Bot onboarding.
pub(super) fn personal_connection(store: BokiStore, state: Wechat) -> impl IntoElement {
    let (detail, action, command): (_, _, fn() -> Command) = match state {
        #[cfg(target_os = "macos")]
        Wechat::Locked => ("messaging.locked", "chatLink.permission", || {
            Command::Authorize
        }),
        #[cfg(target_os = "macos")]
        Wechat::Removing => ("messaging.removing", "action.retry", || Command::Authorize),
        #[cfg(not(target_os = "macos"))]
        Wechat::Locked => ("messaging.locked", "action.retry", || Command::Retry),
        #[cfg(not(target_os = "macos"))]
        Wechat::Removing => ("messaging.removing", "action.retry", || Command::Retry),
        Wechat::Starting | Wechat::Challenge(_) | Wechat::Scanned => {
            ("chatLink.connecting", "action.cancel", || Command::Cancel)
        }
        _ => ("chatLink.personal", "mcp.remove", || Command::Disconnect),
    };
    row()
        .child(row_state(
            move || tr("messaging.wechat"),
            || StatusLook::ATTENTION,
            move || tr(detail),
        ))
        .child(quiet_btn(
            "wechat-disconnect",
            move || tr(action),
            move || board_busy(store),
            move || store.wechat(command()),
        ))
}
