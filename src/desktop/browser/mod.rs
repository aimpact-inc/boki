//! The browser beside a chat: pages a bot and the owner look at together.

pub(crate) mod host;

use host::Action;
use nsh_core::prelude::*;
use nsh_design::{TabsValue, input, spinner, tabs, tabs_list, tabs_trigger, toast_error};

use super::nav::Nav;
use crate::ui::{bar, empty, icon_btn, tr};

/// Where the words in the address box lead: a page, or a search for them.
fn destination(value: &str) -> Option<String> {
    let raw = value.trim();
    if raw.is_empty() {
        return None;
    }
    let url = if raw.contains("://") {
        url::Url::parse(raw).ok()?
    } else if !raw.contains(char::is_whitespace) && raw.contains('.') {
        url::Url::parse(&format!("https://{raw}")).ok()?
    } else {
        if raw.contains(':') {
            return None;
        }
        url::Url::parse_with_params("https://www.google.com/search", &[("q", raw)]).ok()?
    };
    (matches!(url.scheme(), "https" | "http")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.into())
}

#[derive(Clone)]
struct Page {
    id: SharedString,
    /// None while no Host is attached.
    tab: Option<host::Tab>,
    address: String,
}
impl PartialEq for Page {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.address == other.address
    }
}
impl Page {
    fn new(browser: &Option<host::Browser>, id: usize) -> Self {
        Self {
            id: id.to_string().into(),
            tab: browser.as_ref().map(host::Browser::tab),
            address: String::new(),
        }
    }
    fn title(&self) -> String {
        url::Url::parse(&self.address)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| tr("browser.newTab").to_string())
    }
}

pub fn pane(nav: Nav) -> impl IntoElement {
    let browser = stored(use_context::<host::Browsers>().map(|all| all.browser()));
    let pages = signal(vec![Page::new(&browser.get(), 1)]);
    let active = signal(SharedString::from("1"));
    let next = stored(2usize);
    let add = move || {
        let n = next.with(|v| {
            let n = *v;
            *v += 1;
            n
        });
        let page = Page::new(&browser.get(), n);
        let id = page.id.clone();
        pages.update(|v| v.push(page));
        active.set(id);
    };
    let close = move || {
        let id = active.get_untracked();
        let mut tabs = pages.get_untracked();
        let Some(at) = tabs.iter().position(|p| p.id == id) else {
            return;
        };
        tabs.remove(at);
        let selection = tabs.get(at).or_else(|| tabs.last()).map(|p| p.id.clone());
        pages.set(tabs);
        if let Some(next) = selection {
            active.set(next);
        } else {
            add();
        }
    };
    view()
        .test_id("browser-pane")
        .flex_1()
        .child(
            bar()
                .child(
                    scroll()
                        .horizontal()
                        .app_class("min-w-0 flex-1")
                        .child(dynamic(move || {
                            let mut row =
                                tabs_list().accessibility_label(move || Some(tr("browser.tabs")));
                            for page in pages.get() {
                                row = row.child(
                                    tabs_trigger()
                                        .test_id(&format!("browser-tab-{}", page.id))
                                        .value(page.id.clone())
                                        .child(
                                            text(move || SharedString::from(page.title()))
                                                .app_class("max-w-40 line-clamp-1"),
                                        ),
                                );
                            }
                            tabs()
                                .value(move || TabsValue::Controlled(Some(active.get())))
                                .on_value_change(move |v: &SharedString| active.set(v.clone()))
                                .child(row)
                        })),
                )
                .child(icon_btn(
                    "browser-add",
                    "plus",
                    "browser.newTab",
                    false,
                    add,
                ))
                .child(when(
                    move || pages.with(|p| p.len() > 1),
                    move || {
                        icon_btn(
                            "browser-more-close",
                            "minus",
                            "browser.closeTab",
                            false,
                            close,
                        )
                    },
                ))
                .child(icon_btn(
                    "browser-close-pane",
                    "x",
                    "action.close",
                    false,
                    move || nav.browser.set(false),
                )),
        )
        .child(dynamic(move || {
            let id = active.get();
            let tab = pages.with_untracked(|v| v.iter().find(|p| p.id == id).cloned());
            match tab {
                Some(tab) => untracked(move || page(tab, pages).into_element()),
                None => view().into_element(),
            }
        }))
}

fn page(tab: Page, pages: Signal<Vec<Page>>) -> impl IntoElement {
    let address = signal(SharedString::from(tab.address));
    let key = tab.id;
    let failed = signal(None::<&'static str>);
    let viewer = signal(None::<(String, String)>);
    let sender = stored(None::<tokio::sync::mpsc::Sender<Action>>);
    let send = move |action| {
        if sender.with(|s| s.as_ref().is_none_or(|s| s.try_send(action).is_err())) {
            toast_error(tr("browser.notReady"));
        }
    };
    let go = move || match destination(&address.get_untracked()) {
        Some(url) => send(Action::Open(url)),
        None => {
            toast_error(tr("browser.badAddress"));
        }
    };
    let task = spawn(async move {
        if !nsh_core::element::access().is_some_and(|a| a.allows_webviews()) {
            failed.set(Some("browser.notAllowed"));
            return;
        }
        if !nsh_core::element::web_view_available().await {
            failed.set(Some(NO_VIEWER));
            return;
        }
        let Some(tab) = tab.tab else {
            failed.set(Some("browser.gone"));
            return;
        };
        match background(tab.open()).await {
            Ok(Ok(mut page)) => {
                sender.replace(Some(page.tx));
                viewer.set(Some((page.origin, page.url)));
                while let Some(url) = page.location.recv().await {
                    if url != "about:blank" {
                        address.set(url.clone().into());
                        pages.update(|v| {
                            if let Some(p) = v.iter_mut().find(|p| p.id == key) {
                                p.address = url;
                            }
                        });
                    }
                }
                sender.replace(None);
                failed.set(Some("browser.gone"));
            }
            _ => failed.set(Some("browser.noChrome")),
        }
    });
    cleanup(move || task.cancel());
    view()
        .flex_1()
        .child(
            view()
                .app_class("flex-row items-center gap-1 px-2 py-1.5")
                .child(icon_btn(
                    "browser-back",
                    "arrow-left",
                    "action.back",
                    false,
                    move || send(Action::History(-1)),
                ))
                .child(icon_btn(
                    "browser-forward",
                    "arrow-right",
                    "browser.forward",
                    false,
                    move || send(Action::History(1)),
                ))
                .child(icon_btn(
                    "browser-reload",
                    "refresh-cw",
                    "browser.reload",
                    false,
                    move || send(Action::Reload),
                ))
                .child(
                    view()
                        .app_class("min-w-0 flex-1")
                        .on_key_down(move |e: &KeyEvent| {
                            if e.key == "Enter" && viewer.get_untracked().is_some() {
                                go();
                            }
                        })
                        .child(
                            input()
                                .test_id("browser-address-input")
                                .accessibility_label(move || Some(tr("browser.address")))
                                .placeholder(move || Some(tr("browser.address")))
                                .auto_correct(false)
                                .auto_capitalize(AutoCapitalize::None)
                                .value(move || Some(address.get()))
                                .on_change(move |s: &SharedString| address.set(s.clone())),
                        ),
                )
                .child(icon_btn(
                    "browser-go",
                    "arrow-right",
                    "browser.go",
                    move || viewer.with(Option::is_none),
                    go,
                )),
        )
        .child(dynamic(move || {
            if let Some(reason) = failed.get() {
                return view()
                    .test_id("browser-page-failed")
                    .app_class("flex-1 justify-center p-4")
                    .child(empty("globe", reason, view()))
                    .into_element();
            }
            if let Some((origin, url)) = viewer.get() {
                return nsh_core::element::web_view(url)
                    .test_id("browser-page")
                    .allow_origin(origin)
                    .scrollable(false)
                    .on_error(move |_: &str| failed.set(Some("browser.gone")))
                    .on_unavailable(move |_: &str| failed.set(Some(NO_VIEWER)))
                    .flex_1()
                    .into_element();
            }
            view()
                .app_class("flex-1 items-center justify-center")
                .child(spinner())
                .into_element()
        }))
}

/// Without this part of the system no page can be shown.
const NO_VIEWER: &str = if cfg!(target_os = "linux") {
    "browser.noViewerLinux"
} else {
    "browser.noViewer"
};
