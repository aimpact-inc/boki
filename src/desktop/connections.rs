//! User-initiated desktop connections. Only display labels, challenge URLs and state reach NSH.
use crate::{
    connectors::{
        Action, Problem, Provider, State,
        documents::{Preview, Source, valid_title},
        outlook,
    },
    store::BokiStore,
    ui::{locale::l, *},
};
use nsh_core::prelude::*;
use nsh_design::{
    ButtonSize, ButtonVariant, button, dialog, dialog_body, dialog_footer, dialog_header,
    dialog_title, dropdown_menu, dropdown_menu_item,
};

fn problem(p: Problem) -> &'static str {
    l(match p {
        Problem::Missing => "Install the pinned CLI for this device.",
        Problem::Install => "Installation failed. Check Node.js, npm and the connection.",
        Problem::Storage => "Check system key store access and try again.",
        Problem::Admin => "Organization approval is required.",
        Problem::Changed => "The account changed. Check the connection again.",
        Problem::Timeout => "The request expired. Try again.",
        Problem::Conflict => "Another MCP server already uses the name notion.",
        Problem::Auth => "Authorization failed. Check the account and try again.",
        Problem::Attachment => "Choose a valid supported file up to 64 MiB.",
        Problem::Older => "A newer report has already been synced.",
        Problem::Unconfirmed => {
            "An earlier upload is unconfirmed. Check the destination before creating another copy."
        }
        Problem::Save => "Save unconfirmed. Check the destination before retrying.",
        Problem::Invalid => "The service returned an invalid response.",
        Problem::Cli | Problem::Setup => "The connector could not complete the request.",
    })
}
fn hint(p: Provider) -> &'static str {
    l(match p {
        Provider::Notion => {
            "Authorize Notion tools, then choose which bots can use them in Abilities."
        }
        Provider::Feishu => "Save replies to Feishu Docs with a separate lark-cli profile.",
        Provider::DingTalk => {
            "Save replies to DingTalk Docs. Robot delivery is managed separately."
        }
        Provider::Google => "Only files created or opened with this app.",
        Provider::OneDrive => "Access only the Boki folder in OneDrive.",
        Provider::Outlook => {
            "Create email drafts with approval and read calendar events. No mail sending."
        }
    })
}
fn control(
    store: BokiStore,
    p: Provider,
    id: &'static str,
    label: &'static str,
    op: fn() -> Action,
) -> impl IntoElement {
    action_button(
        id,
        l(label),
        ButtonVariant::Outline,
        ButtonSize::Sm,
        None,
        move || {
            store.read(|s| {
                s.maintenance_lock.blocks_mutations()
                    || (id != "connector-cancel" && s.connections.values().any(State::busy))
            })
        },
        move || store.connection(p, op()),
    )
}
pub fn services(store: BokiStore) -> impl IntoElement {
    let states = computed(move || store.read(|s| s.connections.clone()));
    view()
        .test_id("connector-services")
        .gap_3()
        .children(Provider::all().map(move |p| {
            let state = computed(move || states.with(|s| s.get(&p).cloned().unwrap_or_default()));
            view()
                .gap_2()
                .child(body_text(l(p.title())))
                .child(caption_text(hint(p)))
                .child(dynamic(move || {
                    let current = state.get();
                    let mut content = view().gap_2();
                    let mut row = view().flex_row().items_center().gap_2().flex_wrap();
                    match current {
                        State::SigningIn => {
                            row = row
                                .child(loading_spinner("connector-signing-in", l("Connecting")))
                                .child(control(store, p, "connector-cancel", "Cancel", || {
                                    Action::Cancel
                                }));
                        }
                        State::Busy => {
                            row = row.child(loading_spinner("connector-loading", l("Working")));
                        }
                        State::Challenge(url) => {
                            if p.device_code() {
                                content = content.child(super::qr(
                                    "connector-qr",
                                    l("Scan to sign in"),
                                    &url,
                                    3,
                                ));
                            } else {
                                content = content.child(caption_text(l(
                                    "Copy the link and authorize in a browser on this computer.",
                                )));
                            }
                            if let Ok(uri) = url::Url::parse(&url)
                                && let Some(domain) = uri.host_str()
                            {
                                content = content.child(mono_text(domain.to_owned()));
                            }
                            row = row
                                .child(
                                    nsh_design::copy_button()
                                        .test_id("connector-copy")
                                        .value(url)
                                        .label(l("Copy sign-in URL")),
                                )
                                .child(control(store, p, "connector-cancel", "Cancel", || {
                                    Action::Cancel
                                }));
                        }
                        State::Connected { account, profile } => {
                            if p == Provider::Outlook {
                                row = row.child(super::actions::tool_menu(
                                    store,
                                    outlook::ID.into(),
                                    outlook::binding(&profile).into(),
                                ));
                            }
                            row = row
                                .child(body_text(format!("{} · {}", l("Connected"), account)))
                                .child(control(
                                    store,
                                    p,
                                    "connector-disconnect",
                                    "Disconnect",
                                    || Action::Logout,
                                ))
                                .child(control(store, p, "connector-refresh", "Refresh", || {
                                    Action::Check
                                }));
                        }
                        State::Failed(Problem::Missing | Problem::Install) if p.device_code() => {
                            let version = if p == Provider::Feishu {
                                "@larksuite/cli 1.0.101"
                            } else {
                                "dingtalk-workspace-cli 1.0.72"
                            };
                            content = content.child(caption_text(format!(
                                "{} · {version}",
                                problem(if current == State::Failed(Problem::Missing) {
                                    Problem::Missing
                                } else {
                                    Problem::Install
                                })
                            )));
                            row = row
                                .child(control(
                                    store,
                                    p,
                                    "connector-install",
                                    "Install CLI",
                                    || Action::Install,
                                ))
                                .child(control(store, p, "connector-refresh", "Refresh", || {
                                    Action::Check
                                }));
                        }
                        _ => {
                            if let State::Failed(reason) = current {
                                content = content.child(caption_text(problem(reason)))
                            }
                            if current == State::Expired {
                                content = content.child(caption_text(l("Needs re-auth")))
                            }
                            row = row
                                .child(control(store, p, "connector-connect", "Connect", || {
                                    Action::Login
                                }))
                                .child(control(
                                    store,
                                    p,
                                    "connector-refresh",
                                    "Check connection",
                                    || Action::Check,
                                ));
                            if matches!(
                                current,
                                State::Expired
                                    | State::Failed(
                                        Problem::Auth
                                            | Problem::Storage
                                            | Problem::Save
                                            | Problem::Changed
                                    )
                            ) {
                                row = row.child(control(
                                    store,
                                    p,
                                    "connector-disconnect",
                                    "Disconnect",
                                    || Action::Logout,
                                ))
                            }
                        }
                    }
                    content.child(row)
                }))
        }))
}

#[derive(Clone, Copy)]
struct SaveDialog {
    source: Signal<Option<Source>>,
    follow: Signal<bool>,
    owner: Owner,
    store: BokiStore,
    destination: Signal<Option<Provider>>,
    name: Signal<SharedString>,
    review: Signal<Option<Result<Preview, Problem>>>,
    generation: Signal<u64>,
}
impl SaveDialog {
    fn close(self) {
        self.destination.set(None);
        self.source.set(None);
        self.generation.update(|v| *v += 1);
        self.review.set(None);
        self.name.set(SharedString::default());
    }
    fn open(self, p: Provider, source: Source) {
        self.generation.update(|v| *v += 1);
        let generation = self.generation.get_untracked();
        self.review.set(None);
        self.name.set(SharedString::default());
        self.source.set(Some(source.clone()));
        if self.destination.get_untracked() != Some(p) {
            self.destination.set(Some(p));
        }
        let (result, rx) = tokio::sync::oneshot::channel();
        self.store.connection(p, Action::Review { source, result });
        self.owner.run(|| {
            spawn(async move {
                let result = rx.await.unwrap_or(Err(Problem::Storage));
                if self.generation.get_untracked() != generation {
                    return;
                }
                if let Ok(file) = &result {
                    self.follow.set(file.follow);
                    let default = file
                        .filename
                        .as_deref()
                        .and_then(|n| n.rsplit_once('.'))
                        .map(|v| v.0)
                        .unwrap_or_default();
                    self.name
                        .set(file.title().unwrap_or(default).to_owned().into());
                }
                self.review.set(Some(result));
            })
        });
    }
}
pub fn export(
    store: BokiStore,
    identity: String,
    revision: Option<u64>,
    body: SharedString,
) -> impl IntoElement {
    let form = use_context::<SaveDialog>().expect("desktop save dialog");
    let choices = computed(move || {
        store.read(|s| {
            s.connections
                .iter()
                .filter(|(p, s)| p.documents() && matches!(s, State::Connected { .. }))
                .map(|(p, _)| *p)
                .collect::<Vec<_>>()
        })
    });
    let source = identity.clone();
    let reply = body.clone();
    view().child(dynamic(move || {
        if choices.with(Vec::is_empty) {
            return view().into_element();
        }
        let mut menu = dropdown_menu().trigger(
            button()
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .child(l("Save to…")),
        );
        for p in choices.get() {
            let id = source.clone();
            let content = reply.clone();
            menu = menu.child(
                dropdown_menu_item()
                    .label(l(p.title()))
                    .on_select(move |_: &()| {
                        form.open(
                            p,
                            Source {
                                identity: id.clone(),
                                revision,
                                text: content.to_string(),
                                attachment: None,
                            },
                        )
                    }),
            );
        }
        menu.into_element()
    }))
}

// A virtualized message may leave the tree while the provider or native file
// picker responds. Keep a single modal and its immutable source at shell scope.
pub(super) fn save_dialog(store: BokiStore) -> impl IntoElement {
    let form = SaveDialog {
        source: signal(None),
        follow: signal(false),
        owner: Owner::current(),
        store,
        destination: signal(None),
        name: signal(SharedString::default()),
        review: signal(None),
        generation: signal(0),
    };
    let destination = form.destination;
    let name = form.name;
    provide_context(form);
    dynamic(move || {
        let Some(p) = destination.get() else {
            return view().into_element();
        };
        let picking = action_button(
            "export-file",
            l("Choose attachment"),
            ButtonVariant::Outline,
            ButtonSize::Sm,
            Some("paperclip"),
            move || form.review.with(Option::is_none),
            move || {
                let extensions = p.extensions().iter().copied();
                let dialog = file_dialog()
                    .filter(FileFilter::new(l("Report attachments"), extensions))
                    .open_file();

                let generation = form.generation.get_untracked();
                form.owner.run(|| {
                    spawn(async move {
                        let answer = dialog.await;
                        if form.generation.get_untracked() != generation {
                            return;
                        }
                        match answer {
                            Ok(Some(path)) => {
                                if let Some(mut source) = form.source.get_untracked() {
                                    source.attachment = Some(path);
                                    form.open(p, source)
                                }
                            }
                            Ok(None) => (),
                            Err(_) => form.review.set(Some(Err(Problem::Attachment))),
                        }
                    })
                });
            },
        );
        dialog()
            .open(true)
            .dialog_test_id("save-document-dialog")
            .on_open_change(move |visible: &bool| {
                if !visible {
                    form.close()
                }
            })
            .child(dialog_header().child(dialog_title().child(format!(
                "{} · {}",
                l("Save reply"),
                l(p.title())
            ))))
            .child(
                dialog_body().child(
                    view()
                        .gap_2()
                        .child(dynamic(move || {
                            let review = form.review.get();
                            let mut fields = view().gap_2();

                            match review {
                                None => {
                                    fields = fields
                                        .child(loading_spinner("document-review", l("Working")))
                                }
                                Some(Err(e)) => fields = fields.child(body_text(problem(e))),
                                Some(Ok(doc)) => {
                                    if let Some(file) = &doc.filename {
                                        fields = fields.child(body_text(file.clone()));
                                    }
                                    if let Some(t) = doc.title() {
                                        fields = fields.child(body_text(t.to_owned()));
                                        if !doc.unchanged() {
                                            fields = fields.child(caption_text(l(
                                                "This replaces the linked file in this account.",
                                            )));
                                        }
                                    } else {
                                        fields = fields.child(field_group_input(
                                            "export-title",
                                            l("Title"),
                                            l("Document title"),
                                            None,
                                            true,
                                            move || Some(name.get()),
                                            false,
                                            move |v: &SharedString| name.set(v.clone()),
                                        ));
                                    }
                                    if doc.revision.is_some() {
                                        let label = l("Sync future reports from this Lead");
                                        fields = fields.child(
                                            view()
                                                .flex_row()
                                                .gap_2()
                                                .items_center()
                                                .child(body_text(label))
                                                .child(labelled_switch(
                                                    "follow-topic",
                                                    label,
                                                    form.follow,
                                                    false,
                                                    move |v| form.follow.set(*v),
                                                )),
                                        );
                                    }
                                }
                            }
                            fields
                        }))
                        .child(view().flex_row().child(picking)),
                ),
            )
            .child(dialog_footer().child(dynamic(move || {
                let ready = form.review.get().and_then(Result::ok);
                let (action, disabled) = match &ready {
                    Some(doc) if doc.unchanged() && doc.follow != form.follow.get() => {
                        (l("Save sync setting"), false)
                    }
                    Some(doc) if doc.unchanged() => (l("Already synced"), true),
                    Some(doc) if doc.title().is_some() => (l("Overwrite existing file"), false),
                    Some(doc) if doc.filename.is_some() => (l("Upload attachment"), false),
                    _ => (l("Create document"), ready.is_none()),
                };
                view()
                    .flex_row()
                    .gap_2()
                    .child(action_button(
                        "export-cancel",
                        l("Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Sm,
                        None,
                        false,
                        move || form.close(),
                    ))
                    .child(action_button(
                        "export-save",
                        action,
                        ButtonVariant::Default,
                        ButtonSize::Sm,
                        None,
                        move || {
                            disabled
                                || !valid_title(name.get().trim())
                                || store.read(|s| {
                                    s.maintenance_lock.blocks_mutations()
                                        || s.connections.values().any(State::busy)
                                })
                        },
                        move || {
                            if let Some(doc) = &ready {
                                let mut doc = doc.clone();
                                doc.follow = doc.revision.is_some() && form.follow.get_untracked();
                                store.connection(
                                    p,
                                    Action::Save {
                                        title: name.get_untracked().trim().to_owned(),
                                        preview: Box::new(doc),
                                    },
                                );
                                form.close()
                            }
                        },
                    ))
            })))
            .into_element()
    })
}
