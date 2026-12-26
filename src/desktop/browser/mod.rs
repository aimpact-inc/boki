mod host;
use super::team::Nav;
use crate::ui::{caption_text, icon_action, section_heading};
use host::Action;
use nsh_core::prelude::*;
use nsh_design::{input, toast_error};

fn destination(value: &str) -> Option<String> {
    let url = url::Url::parse(value.trim()).ok()?;
    (url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.into())
}

pub(super) fn pane(nav: Nav) -> impl IntoElement {
    let address = signal(SharedString::default());

    let error = signal(None::<SharedString>);
    let viewer = signal(None::<(String, String)>);
    let sender = stored(None::<tokio::sync::mpsc::Sender<Action>>);
    let send = move |action| {
        if sender.with(|s| s.as_ref().is_none_or(|s| s.try_send(action).is_err())) {
            toast_error("Browser is not ready.");
        }
    };
    let go = move || match destination(&address.get_untracked()) {
        Some(url) => send(Action::Open(url)),
        None => {
            toast_error("Enter an HTTPS address without credentials.");
        }
    };
    let task = spawn(async move {
        if !nsh_core::element::access().is_some_and(|a| a.allows_webviews()) {
            error.set(Some(
                "This build does not have permission to show a browser.".into(),
            ));
            return;
        }
        if !nsh_core::element::web_view_available().await {
            error.set(Some(
                "Install the system WebView before opening the browser.".into(),
            ));
            return;
        }
        match background(host::open()).await{
            Ok(Ok(mut page))=>{
                sender.replace(Some(page.tx));
                viewer.set(Some((page.origin,page.url)));
                while let Some(url)=page.location.recv().await {
                    if url!="about:blank" {address.set(url.into());}
                }
                sender.replace(None);
                error.set(Some("Browser disconnected. Close the pane and reopen it to retry.".into()));
            }
            _=>error.set(Some("Could not start a private browser. Check that Chrome, Chromium or Edge is installed.".into()))
        }
    });
    cleanup(move || task.cancel());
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
                .child(section_heading("Browser", 2))
                .child(icon_action(
                    "browser-more-close",
                    "x",
                    "Close private tab",
                    false,
                    move || nav.browser.set(false),
                )),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .child(icon_action(
                    "browser-back",
                    "arrow-left",
                    "Back",
                    false,
                    move || send(Action::History(-1)),
                ))
                .child(icon_action(
                    "browser-forward",
                    "arrow-right",
                    "Forward",
                    false,
                    move || send(Action::History(1)),
                ))
                .child(icon_action(
                    "browser-reload",
                    "refresh-cw",
                    "Reload",
                    false,
                    move || send(Action::Reload),
                ))
                .child(
                    view().flex_1().child(
                        input()
                            .test_id("browser-address-input")
                            .placeholder("https://")
                            .value(move || Some(address.get()))
                            .on_change(move |s: &SharedString| address.set(s.clone())),
                    ),
                )
                .child(icon_action(
                    "browser-go",
                    "arrow-up",
                    "Go",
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
                        error.set(Some("Could not load the private viewer.".into()))
                    })
                    .on_unavailable(move |_: &str| {
                        error.set(Some("System WebView unavailable.".into()))
                    })
                    .flex_1()
                    .into_element();
            }
            caption_text("Starting a private browser…").into_element()
        }))
}
