pub(crate) mod host;
use super::team::Nav;
use crate::ui::{caption_text, icon_action, section_heading};
use host::Action;
use nsh_core::prelude::*;
use nsh_design::{input, toast_error};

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
    tab: host::Tab,
    address: String,
}
impl PartialEq for Page {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.address == other.address
    }
}
impl Page {
    fn new(browser: &host::Browser, id: usize) -> Self {
        Self {
            id: id.to_string().into(),
            tab: browser.tab(),
            address: String::new(),
        }
    }
    fn title(&self) -> String {
        url::Url::parse(&self.address)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| crate::ui::locale::l("New tab").into())
    }
}

pub(super) fn pane(nav: Nav) -> impl IntoElement {
    use nsh_design::{TabsValue, tabs, tabs_list, tabs_trigger};
    let browser = stored(host::Browser::default());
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
        active.set(id)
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
            active.set(next)
        } else {
            add()
        }
    };
    view()
        .test_id("browser-pane")
        .flex_1()
        .gap_2()
        .p_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(section_heading(crate::ui::locale::l("Browser"), 2))
                .child(icon_action(
                    "browser-add",
                    "plus",
                    crate::ui::locale::l("New tab"),
                    false,
                    add,
                ))
                .child(icon_action(
                    "browser-more-close",
                    "x",
                    crate::ui::locale::l("Close tab"),
                    false,
                    close,
                ))
                .child(icon_action(
                    "browser-close-pane",
                    "panel-right",
                    crate::ui::locale::l("Close browser"),
                    false,
                    move || nav.browser.set(false),
                )),
        )
        .child(scroll().horizontal().h(px(42.)).child(dynamic(move || {
            let mut row = tabs_list().accessibility_label(crate::ui::locale::l("Browser tabs"));
            for page in pages.get() {
                row = row.child(
                    tabs_trigger()
                        .test_id(&format!("browser-tab-{}", page.id))
                        .value(page.id.clone())
                        .child(text(format!("{} · {}", page.id, page.title())).number_of_lines(1)),
                )
            }
            tabs()
                .value(move || TabsValue::Controlled(Some(active.get())))
                .on_value_change(move |v: &SharedString| active.set(v.clone()))
                .child(row)
        })))
        .child(dynamic(move || {
            let id = active.get();
            let Some(tab) = pages.with_untracked(|v| v.iter().find(|p| p.id == id).cloned()) else {
                return view().into_element();
            };
            page(tab, pages).into_element()
        }))
}
fn page(tab: Page, pages: Signal<Vec<Page>>) -> impl IntoElement {
    let address = signal(SharedString::from(tab.address));
    let key = tab.id;
    let error = signal(None::<SharedString>);
    let viewer = signal(None::<(String, String)>);
    let sender = stored(None::<tokio::sync::mpsc::Sender<Action>>);
    let send = move |action| {
        if sender.with(|s| s.as_ref().is_none_or(|s| s.try_send(action).is_err())) {
            toast_error(crate::ui::locale::l("Browser is not ready."));
        }
    };
    let go = move || match destination(&address.get_untracked()) {
        Some(url) => send(Action::Open(url)),
        None => {
            toast_error(crate::ui::locale::l("Enter a web address or search terms."));
        }
    };
    let task = spawn(async move {
        if !nsh_core::element::access().is_some_and(|a| a.allows_webviews()) {
            error.set(Some(
                crate::ui::locale::l("This build does not have permission to show a browser.")
                    .into(),
            ));
            return;
        }
        if !nsh_core::element::web_view_available().await {
            error.set(Some(
                crate::ui::locale::l("Install the system WebView before opening the browser.")
                    .into(),
            ));
            return;
        }
        match background(tab.tab.open()).await{
            Ok(Ok(mut page))=>{
                sender.replace(Some(page.tx));
                viewer.set(Some((page.origin,page.url)));
                while let Some(url)=page.location.recv().await {
                    if url!="about:blank"{
                        address.set(url.clone().into());
                        pages.update(|v|if let Some(p)=v.iter_mut().find(|p|p.id==key){p.address=url;});
                    }
                }
                sender.replace(None);
                error.set(Some(crate::ui::locale::l("Browser disconnected. Close the pane and reopen it to retry.").into()));
            }
            _=>error.set(Some(crate::ui::locale::l("Could not start a private browser. Check that Chrome, Chromium or Edge is installed.").into()))
        }
    });
    cleanup(move || task.cancel());
    view()
        .flex_1()
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .child(icon_action(
                    "browser-back",
                    "arrow-left",
                    crate::ui::locale::l("Back"),
                    false,
                    move || send(Action::History(-1)),
                ))
                .child(icon_action(
                    "browser-forward",
                    "arrow-right",
                    crate::ui::locale::l("Forward"),
                    false,
                    move || send(Action::History(1)),
                ))
                .child(icon_action(
                    "browser-reload",
                    "refresh-cw",
                    crate::ui::locale::l("Reload"),
                    false,
                    move || send(Action::Reload),
                ))
                .child(
                    view()
                        .flex_1()
                        .on_key_down(move |e: &KeyEvent| {
                            if e.key == "Enter" && viewer.get_untracked().is_some() {
                                go()
                            }
                        })
                        .child(
                            input()
                                .test_id("browser-address-input")
                                .placeholder(crate::ui::locale::l("Search or enter address"))
                                .value(move || Some(address.get()))
                                .on_change(move |s: &SharedString| address.set(s.clone())),
                        ),
                )
                .child(icon_action(
                    "browser-go",
                    "arrow-up",
                    crate::ui::locale::l("Go"),
                    move || viewer.get().is_none(),
                    go,
                )),
        )
        .child(dynamic(move || {
            if let Some(reason) = error.get() {
                return view()
                    .test_id("browser-page-failed")
                    .child(caption_text(reason))
                    .into_element();
            }
            if let Some((origin, url)) = viewer.get() {
                return nsh_core::element::web_view(url)
                    .test_id("browser-page")
                    .allow_origin(origin)
                    .scrollable(false)
                    .on_error(move |_: &str| {
                        error.set(Some(
                            crate::ui::locale::l("Could not load the private viewer.").into(),
                        ))
                    })
                    .on_unavailable(move |_: &str| {
                        error.set(Some(
                            if cfg!(target_os = "linux") {
                                crate::ui::locale::l(
                                    "Install WebKitGTK 6.0 (libwebkitgtk-6.0-4) and restart Boki.",
                                )
                            } else {
                                crate::ui::locale::l("System WebView unavailable.")
                            }
                            .into(),
                        ))
                    })
                    .flex_1()
                    .into_element();
            }
            caption_text(crate::ui::locale::l("Starting a private browser…")).into_element()
        }))
}
