//! Boki desktop. The rail, reading pane and inspector follow the desktop-bot-app shell.
#![cfg(not(any(target_os = "ios", target_os = "android")))]
mod actions;
pub(crate) mod browser;
mod chat;
mod connections;
mod groups;
mod inbox;
mod remote;
mod reports;
pub(crate) mod settings;
mod team;
pub(crate) mod voice;
mod workbench;
use crate::store::{DesktopTab, boki_store};
use nsh_core::prelude::*;
use nsh_design::{CommandItem, command_dialog};

pub fn desktop_shell() -> impl IntoElement {
    let store = boki_store();
    settings::init();
    let save_dialog = connections::save_dialog(store);
    effect(crate::ui::locale::sync_language);
    let quick = signal(false);
    on_key("mod+k", move |_| quick.set(!quick.get_untracked()));
    on_key("mod+,", move |_| store.set_desktop_tab(DesktopTab::General));
    on_key("escape", move |_| quick.set(false));
    view()
        .test_id("desktop-shell")
        .flex_1()
        .child(team::shell(store, quick))
        .child(save_dialog)
}

fn quick_switcher_dialog(nav: team::Nav, open: Signal<bool>) -> impl IntoElement {
    use byok_bot_collaboration::rules::Standing;
    let store = nav.store;
    let commands =
        computed(move || {
            let mut items = Vec::new();
            if !open.get() {
                return items;
            }
            let b = nav.board.get();
            for a in b.agents.iter().filter(|a| a.standing != Standing::Archived) {
                items.push(
                    CommandItem::new(format!("bot/{}", a.main), a.name.clone())
                        .group(crate::ui::locale::l("Bots")),
                );
            }
            for g in &b.groups {
                items.push(
                    CommandItem::new(format!("group/{}", g.id), g.name.clone())
                        .group(crate::ui::locale::l("Groups")),
                );
            }
            for t in b.topics.iter().filter(|t| !t.archived) {
                items.push(
                    CommandItem::new(format!("topic/{}", t.id), t.title.clone())
                        .group(crate::ui::locale::l("Topics"))
                        .keywords(t.tags.clone()),
                );
            }
            for t in store
                .read(|s| s.threads.clone())
                .into_iter()
                .filter(|t| t.kind != crate::store::ThreadKind::Main)
            {
                items.push(
                    CommandItem::new(format!("thread/{}", t.id), t.title)
                        .group(crate::ui::locale::l("Threads")),
                );
            }
            items.extend(DesktopTab::ALL.map(|t| {
                CommandItem::new(t.id(), t.label()).group(crate::ui::locale::l("Workspace"))
            }));
            items
        });
    command_dialog()
        .open(open)
        .items(commands)
        .dialog_test_id("desktop-quick-dialog")
        .placeholder(crate::ui::locale::l(
            "Search bots, groups, topics and threads…",
        ))
        .on_open_change(move |next: &bool| open.set(*next))
        .on_select(move |key: &SharedString| {
            if let Some(tab) = DesktopTab::ALL.into_iter().find(|t| t.id() == key.as_ref()) {
                if tab == DesktopTab::Team {
                    nav.open_group(None, None)
                } else {
                    store.set_desktop_tab(tab)
                }
            } else if let Some((kind, id)) = key.split_once('/') {
                match kind {
                    "thread" | "bot" => nav.start(id),
                    "group" => nav.open_group(Some(id.into()), None),
                    "topic" => {
                        if let Some(t) =
                            nav.board.get_untracked().topics.iter().find(|t| t.id == id)
                        {
                            nav.open_group(Some(t.group_id.clone()), Some(t.id.clone()))
                        }
                    }
                    _ => {}
                }
            }
            open.set(false);
        })
}

fn tab_test_id(tab: DesktopTab) -> &'static str {
    match tab {
        DesktopTab::Abilities => "nav-tab-abilities",
        DesktopTab::Connections => "nav-tab-connections",
        DesktopTab::Channels => "nav-tab-channels",
        DesktopTab::General => "nav-tab-general",
        DesktopTab::Chat => "nav-tab-chat",
        DesktopTab::Device => "nav-tab-device",
        DesktopTab::Automation => "nav-tab-automation",
        DesktopTab::Team => "nav-tab-team",
        DesktopTab::Accounts => "nav-tab-accounts",
        DesktopTab::Providers => "nav-tab-providers",
        DesktopTab::Skills => "nav-tab-skills",
        DesktopTab::Plugins => "nav-tab-plugins",
        DesktopTab::Mcp => "nav-tab-mcp",
        DesktopTab::Remote => "nav-tab-remote",
        DesktopTab::Updates => "nav-tab-updates",
    }
}

fn qr(id: &'static str, label: &'static str, value: &str, scale: u32) -> AnyElement {
    let Ok(code) = qrcode::QrCode::new(value.as_bytes()) else {
        return crate::ui::caption_text(crate::ui::locale::l("The QR code is too large."))
            .into_element();
    };
    let edge = px((code.width() as u32 + 8) as f32 * scale as f32);
    let xml = code
        .render::<qrcode::render::svg::Color>()
        .quiet_zone(true)
        .module_dimensions(scale, scale)
        .build();
    svg(nsh_core::element::ImageSrc::svg_markup(&xml))
        .test_id(id)
        .accessible(true)
        .label(label)
        .w(edge)
        .h(edge)
        .into_element()
}
