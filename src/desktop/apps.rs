//! Settings → Apps: the services bots read from and write to, and saving an answer or a report
//! there.

use byok_bot_collaboration::rules::Standing;
use nsh_core::prelude::*;
use nsh_design::{
    ButtonSize, ButtonVariant, button, dialog, dialog_body, dialog_header, dialog_title,
    dropdown_menu, dropdown_menu_item, dropdown_menu_label, icon, spinner, toast_error,
};
use tokio::sync::oneshot;

use super::abilities::bots_pick;
use crate::board::BoardAction;
use crate::board::reports::{Change, Report};
use crate::connectors::documents::{self, Format, Preview, Source, Watched, valid_title};
use crate::connectors::{Action, NOTION, NOTION_URL, Problem, Provider, State, outlook};
use crate::store::BokiStore;
use crate::trf;
use crate::ui::{
    MenuAction, Pick, StatusLook, caption, centered_panel, copy_btn, form_field, held_dialog,
    icon_tile, label, label_strong, may_open, mono, open_link, page, pick_btn, qr_code, quiet_btn,
    row, row_menu, row_state, row_text, rows, say, text_input, toggle, tr,
};

/// What went wrong, and what the owner can do about it.
fn problem(p: Problem) -> SharedString {
    tr(match p {
        Problem::Missing => "apps.needsSetup",
        Problem::Install => "apps.setupFailed",
        Problem::Storage => "stopped.keychain",
        Problem::Admin => "apps.needsAdmin",
        Problem::Changed => "apps.accountChanged",
        Problem::Timeout => "apps.expired",
        Problem::Conflict => "apps.nameTaken",
        Problem::Auth => "apps.refused",
        Problem::Print => "apps.needsBrowser",
        Problem::Attachment => "apps.badFile",
        Problem::Older => "apps.newerThere",
        Problem::Unconfirmed => "apps.unsureEarlier",
        Problem::Save => "apps.unsureSaved",
        Problem::Invalid | Problem::Cli | Problem::Setup => "apps.trouble",
    })
}

fn hint(p: Provider) -> &'static str {
    match p {
        Provider::Notion => "apps.notion",
        Provider::Feishu | Provider::DingTalk => "apps.docs",
        Provider::Google => "apps.google",
        Provider::OneDrive => "apps.onedrive",
        Provider::Outlook => "apps.outlook",
    }
}

fn glyph(p: Provider) -> &'static str {
    match p {
        Provider::Outlook => "mail",
        Provider::Google | Provider::OneDrive => "folder",
        _ => "file-text",
    }
}

/// One of these runs at a time.
fn busy(store: BokiStore) -> bool {
    store.read(|s| s.maintenance_lock.blocks_mutations() || s.connections.values().any(State::busy))
}

/// The files that follow a service, open in a dialog.
type Files = Signal<Option<(Provider, Vec<Watched>)>>;

pub fn apps_page(store: BokiStore) -> impl IntoElement {
    let files: Files = signal(None);
    effect(move || untracked(|| store.check_connections(Provider::all())));
    page(
        "connector-services",
        "nav.connections",
        view(),
        view()
            .child(rows().children(Provider::all().map(move |p| service(store, p, files))))
            .child(files_dialog(store, files)),
    )
}

fn ask(
    store: BokiStore,
    p: Provider,
    id: &'static str,
    key: &'static str,
    action: fn() -> Action,
) -> impl IntoElement {
    quiet_btn(
        id,
        move || tr(key),
        move || busy(store),
        move || store.connection(p, action()),
    )
}

fn service(store: BokiStore, p: Provider, files: Files) -> impl IntoElement {
    let state =
        computed(move || store.read(|s| s.connections.get(&p).cloned().unwrap_or_default()));
    let look = move || {
        state.with(|s| match s {
            State::Busy | State::SigningIn | State::Challenge(_) => StatusLook::BUSY,
            State::Connected { .. } => StatusLook::GOOD,
            State::Expired => StatusLook::ATTENTION,
            State::Failed(reason) if *reason != Problem::Missing => StatusLook::ATTENTION,
            State::Failed(_) | State::Unchecked | State::Off => StatusLook::QUIET,
        })
    };
    let detail = move || match state.get() {
        State::Connected { account, .. } if p.names_account() => account.into(),
        State::Connected { .. } => tr("apps.connected"),
        State::Busy => tr("mcp.checking"),
        State::SigningIn | State::Challenge(_) => tr("apps.signingIn"),
        // Nothing went wrong yet: the service needs a first step.
        State::Unchecked | State::Off | State::Failed(Problem::Missing) => tr(hint(p)),
        State::Failed(reason) => problem(reason),
        State::Expired => tr("accounts.signInNeeded"),
    };
    row()
        .test_id("connector-row")
        .child(icon_tile(glyph(p)))
        .child(row_state(move || say(p.title()), look, detail))
        .child(dynamic(move || {
            let state = state.get();
            untracked(move || service_actions(store, p, state, files).into_element())
        }))
        .child(when(
            move || state.with(|s| matches!(s, State::Challenge(_))),
            move || {
                view()
                    .app_class("w-full pb-1")
                    .child(dynamic(move || match state.get() {
                        State::Challenge(url) => untracked(move || sign_in(p, url).into_element()),
                        _ => view().into_element(),
                    }))
            },
        ))
}

fn service_actions(store: BokiStore, p: Provider, state: State, files: Files) -> impl IntoElement {
    let line = view().app_class("flex-row flex-wrap items-center gap-3");
    match state {
        State::Busy => line,
        State::SigningIn | State::Challenge(_) => line.child(quiet_btn(
            "connector-cancel",
            move || tr("action.cancel"),
            move || store.read(|s| s.maintenance_lock.blocks_mutations()),
            move || store.connection(p, Action::Cancel),
        )),
        State::Connected { account, profile } => {
            let connected = State::Connected {
                account,
                profile: profile.clone(),
            };
            let scope = p
                .documents()
                .then(|| documents::scope(p, &connected).ok())
                .flatten();
            let mut actions = Vec::new();
            if scope.is_some() {
                actions.push(MenuAction::new(
                    "sync-files",
                    "apps.files",
                    "paperclip",
                    move || load_files(store, p, None, files),
                ));
            }
            actions.push(
                MenuAction::new("connector-refresh", "apps.check", "refresh-cw", move || {
                    store.connection(p, Action::Check);
                })
                .disabled(move || busy(store)),
            );
            actions.push(
                MenuAction::new("connector-disconnect", "mcp.remove", "power", move || {
                    store.connection(p, Action::Logout);
                })
                .destructive()
                .disabled(move || busy(store)),
            );
            line.child(scope.map(|scope| report_bots(store, scope).into_element()))
                // What bots read and write there, beside what is kept there.
                .child(
                    match p {
                        Provider::Outlook => Some((outlook::ID, outlook::binding(&profile))),
                        Provider::Notion => Some((NOTION, NOTION_URL.to_owned())),
                        _ => None,
                    }
                    .map(|(id, url)| bots_pick(store, id.into(), url.into()).into_element()),
                )
                .child(row_menu("connector-menu", move || say(p.title()), actions))
        }
        State::Failed(Problem::Missing | Problem::Install) if p.device_code() => {
            line.child(ask(store, p, "connector-install", "apps.setUp", || {
                Action::Install
            }))
        }
        state => {
            let stuck = matches!(
                state,
                State::Expired
                    | State::Failed(
                        Problem::Auth | Problem::Storage | Problem::Save | Problem::Changed
                    )
            );
            let failed = matches!(state, State::Failed(_));
            line.child(stuck.then(|| {
                ask(store, p, "connector-disconnect", "mcp.remove", || {
                    Action::Logout
                })
                .into_element()
            }))
            .child(failed.then(|| {
                ask(store, p, "connector-refresh", "apps.check", || {
                    Action::Check
                })
                .into_element()
            }))
            .child(ask(
                store,
                p,
                "connector-connect",
                if stuck {
                    "accounts.signIn"
                } else {
                    "apps.connect"
                },
                || Action::Login,
            ))
        }
    }
}

/// How to sign in: a code for the phone, or a page for the browser.
fn sign_in(p: Provider, url: String) -> impl IntoElement {
    let host = url::Url::parse(&url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    let link = SharedString::from(url);
    let shown = link.clone();
    let copied = link.clone();
    let opens = !p.device_code() && may_open(&link);
    centered_panel("connector-challenge")
        .child(label(move || {
            tr(if p.device_code() {
                "messaging.scan"
            } else {
                "apps.finishInBrowser"
            })
        }))
        .child(p.device_code().then(|| {
            qr_code("connector-qr", computed(move || Some(shown.clone())), 180.0).into_element()
        }))
        .child(mono(host))
        .child(
            view()
                .app_class("flex-row items-center gap-2")
                .child(copy_btn("connector-copy", "login.copyLink", move || {
                    Some(copied.clone())
                }))
                .child(
                    opens.then(|| open_link("connector-open", "login.open", link).into_element()),
                ),
        )
}

/// Whose reports go to this account by themselves.
fn report_bots(store: BokiStore, scope: String) -> impl IntoElement {
    let bots = computed(move || {
        store.read(|s| {
            s.board
                .agents
                .iter()
                .filter(|a| a.standing != Standing::Archived)
                .map(|a| {
                    let on = s
                        .board
                        .reports
                        .subscriptions
                        .get(&a.id)
                        .is_some_and(|v| v.contains(&scope));
                    (a.id.clone(), a.name.clone(), on, scope.clone())
                })
                .collect::<Vec<_>>()
        })
    });
    dynamic(move || {
        let bots = bots.get();
        let on: Vec<_> = bots.iter().filter(|b| b.2).map(|b| b.1.as_str()).collect();
        let title = if on.is_empty() {
            tr("apps.keepReports")
        } else {
            trf!("apps.keepsReports", names = on.join(", "))
        };
        pick_btn(
            "report-sync-bots",
            true,
            title,
            std::iter::once(Pick::Title(tr("apps.keepReportsOf")))
                .chain(bots.into_iter().map(|(bot, name, on, scope)| {
                    Pick::choice(name, on, move || {
                        store.board_action(BoardAction::Report(Box::new(Change::Subscribe {
                            bot: bot.clone(),
                            scope: scope.clone(),
                            enabled: !on,
                        })));
                    })
                }))
                .collect(),
        )
    })
}

fn load_files(store: BokiStore, p: Provider, remove: Option<String>, files: Files) {
    let (result, answer) = oneshot::channel();
    store.connection(p, Action::Links { remove, result });
    spawn(async move {
        if let Ok(Ok(list)) = answer.await {
            files.set(Some((p, list)));
        } else {
            toast_error(tr("apps.filesFailed"));
        }
    });
}

fn files_dialog(store: BokiStore, files: Files) -> impl IntoElement {
    dynamic(move || {
        let Some((p, list)) = files.get() else {
            return view().into_element();
        };
        dialog()
            .dialog_test_id("files-dialog")
            .panel_class("max-w-md")
            .open(true)
            .on_open_change(move |open: &bool| {
                if !*open {
                    files.set(None);
                }
            })
            .child(dialog_header().child(dialog_title().child(text(move || tr("apps.files")))))
            .child(dialog_body().child(if list.is_empty() {
                caption(move || tr("apps.noFiles")).into_element()
            } else {
                rows()
                    .children(list.into_iter().map(move |file| {
                        row()
                            .child(icon_tile("paperclip"))
                            .child(row_text(
                                SharedString::from(file.name),
                                SharedString::default(),
                            ))
                            .child(quiet_btn(
                                "stop-file-sync",
                                move || tr("messaging.stop"),
                                false,
                                move || load_files(store, p, Some(file.key.clone()), files),
                            ))
                    }))
                    .into_element()
            }))
            .into_element()
    })
}

/// What is being saved, and where. A message may scroll out of the tree while the service or the
/// file picker answers, so this lives with the window.
#[derive(Clone, Copy)]
struct SaveDialog {
    store: BokiStore,
    owner: Owner,
    choices: Memo<Vec<Provider>>,
    destination: Signal<Option<Provider>>,
    source: Signal<Option<Source>>,
    review: Signal<Option<Result<Preview, Problem>>>,
    name: Signal<SharedString>,
    follow: Signal<bool>,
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
        self.source.set(Some(source.clone()));
        self.prepare(p, None, move |result| Action::Review { source, result });
    }

    fn prepare(
        self,
        p: Provider,
        title: Option<String>,
        action: impl FnOnce(oneshot::Sender<Result<Preview, Problem>>) -> Action,
    ) {
        self.generation.update(|v| *v += 1);
        let generation = self.generation.get_untracked();
        self.review.set(None);
        self.name.set(SharedString::default());
        if self.destination.get_untracked() != Some(p) {
            self.destination.set(Some(p));
        }
        let (result, answer) = oneshot::channel();
        self.store.connection(p, action(result));
        self.owner.run(|| {
            spawn(async move {
                let result = answer.await.unwrap_or(Err(Problem::Storage));
                if self.generation.get_untracked() != generation {
                    return;
                }
                if let Ok(file) = &result {
                    self.follow.set(file.follow);
                    let stem = file
                        .filename
                        .as_deref()
                        .and_then(|n| n.rsplit_once('.'))
                        .map_or("", |v| v.0);
                    let name = file.title().or(title.as_deref()).unwrap_or(stem);
                    self.name.set(name.to_owned().into());
                }
                self.review.set(Some(result));
            })
        });
    }

    /// Sends a file of the owner's instead of the words.
    fn pick_file(self, p: Provider) {
        let picked = file_dialog()
            .filter(FileFilter::new(
                tr("apps.fileKinds").to_string(),
                p.extensions().iter().copied(),
            ))
            .open_file();
        let generation = self.generation.get_untracked();
        self.owner.run(|| {
            spawn(async move {
                let picked = picked.await;
                if self.generation.get_untracked() != generation {
                    return;
                }
                match picked {
                    Ok(Some(path)) => {
                        if let Some(mut source) = self.source.get_untracked() {
                            source.attachment = Some(path);
                            self.open(p, source);
                        }
                    }
                    Ok(None) => {}
                    Err(_) => self.review.set(Some(Err(Problem::Attachment))),
                }
            })
        });
    }

    fn save(self, p: Provider) {
        let Some(Ok(mut doc)) = self.review.get_untracked() else {
            return;
        };
        doc.follow = can_follow(&doc) && self.follow.get_untracked();
        self.store.connection(
            p,
            Action::Save {
                title: self.name.get_untracked().trim().to_owned(),
                preview: Box::new(doc),
            },
        );
        self.close();
    }
}

fn can_follow(doc: &Preview) -> bool {
    !doc.report && (doc.revision.is_some() || doc.filename.is_some())
}

/// Saves an answer to one of the connected services. Nothing without one.
pub fn save_menu(identity: String, revision: Option<u64>, reply: SharedString) -> impl IntoElement {
    let form = use_context::<SaveDialog>().expect("desktop save dialog");
    dynamic(move || {
        let choices = form.choices.get();
        if choices.is_empty() {
            return view().into_element();
        }
        let mut menu = dropdown_menu()
            .trigger(
                button()
                    .test_id("message-save")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .accessibility_label(move || Some(tr("apps.saveTo")))
                    .child(
                        icon()
                            .name("cloud-upload")
                            .size(16.0)
                            .icon_class("text-muted-foreground"),
                    ),
            )
            .child(dropdown_menu_label().child(text(move || tr("apps.saveTo"))));
        for p in choices {
            let source = Source {
                identity: identity.clone(),
                revision,
                text: reply.to_string(),
                attachment: None,
            };
            menu = menu.child(
                dropdown_menu_item()
                    .label(say(p.title()))
                    .on_select(move |_: &()| form.open(p, source.clone())),
            );
        }
        menu.into_element()
    })
}

pub fn save_report(p: Provider, report: std::sync::Arc<Report>, format: Format) {
    let form = use_context::<SaveDialog>().expect("desktop save dialog");
    form.source.set(None);
    form.prepare(p, Some(report.draft.title.clone()), move |result| {
        Action::ReviewReport {
            report,
            format,
            result,
        }
    });
}

pub fn save_dialog(store: BokiStore) -> impl IntoElement {
    let choices = computed(move || {
        store.read(|s| {
            s.connections
                .iter()
                .filter(|(p, s)| p.documents() && matches!(s, State::Connected { .. }))
                .map(|(p, _)| *p)
                .collect::<Vec<_>>()
        })
    });
    let form = SaveDialog {
        store,
        owner: Owner::current(),
        choices,
        destination: signal(None),
        source: signal(None),
        review: signal(None),
        name: signal(SharedString::default()),
        follow: signal(false),
        generation: signal(0),
    };
    provide_context(form);
    dynamic(move || match form.destination.get() {
        Some(p) => untracked(move || save_form(form, p).into_element()),
        None => view().into_element(),
    })
}

fn save_form(form: SaveDialog, p: Provider) -> impl IntoElement {
    let ready =
        move |f: fn(&Preview) -> bool| form.review.with(|r| matches!(r, Some(Ok(doc)) if f(doc)));
    let same = move || ready(Preview::unchanged);
    let follow_changed = move || {
        form.review
            .with(|r| matches!(r, Some(Ok(doc)) if doc.follow != form.follow.get()))
    };
    held_dialog(
        "save-document-dialog",
        move || trf!("apps.saveIn", name = say(p.title())),
        true,
        move || form.close(),
        ("export-save", move || {
            tr(if same() && !follow_changed() {
                "apps.savedAlready"
            } else if !same() && ready(|d| d.title().is_some()) {
                "apps.replace"
            } else {
                "action.save"
            })
        }),
        move || {
            !ready(|_| true)
                || (same() && !follow_changed())
                || !valid_title(form.name.get().trim())
                || busy(form.store)
        },
        move || form.save(p),
        view()
            .app_class("gap-4")
            .child(dynamic(move || {
                let review = form.review.get();
                untracked(move || match review {
                    None => spinner().test_id("document-review").into_element(),
                    Some(Err(reason)) => label(move || problem(reason)).into_element(),
                    Some(Ok(doc)) => reviewed(form, doc).into_element(),
                })
            }))
            .child(when(
                move || form.source.with(Option::is_some),
                move || {
                    view().app_class("flex-row").child(quiet_btn(
                        "export-file",
                        move || tr("apps.sendFile"),
                        move || form.review.with(Option::is_none),
                        move || form.pick_file(p),
                    ))
                },
            )),
    )
}

fn reviewed(form: SaveDialog, doc: Preview) -> impl IntoElement {
    let follow = if doc.filename.is_some() {
        "apps.followFile"
    } else {
        "apps.followTopic"
    };
    let there = doc.title().map(|t| SharedString::from(t.to_owned()));
    let same = doc.unchanged();
    let follows = can_follow(&doc);
    let body = view().app_class("gap-4").child(
        doc.filename
            .map(|name| caption(SharedString::from(name)).into_element()),
    );
    match there {
        Some(title) => body.child(
            view()
                .app_class("gap-0.5")
                .child(label_strong(title))
                .child((!same).then(|| caption(move || tr("apps.replaces")).into_element())),
        ),
        None => body.child(form_field(
            "reports.name",
            text_input("export-title", "reports.name", "", false, form.name),
        )),
    }
    .child(follows.then(|| {
        view()
            .app_class("flex-row items-center justify-between gap-3")
            .child(
                view()
                    .app_class("min-w-0 flex-1")
                    .child(label(move || tr(follow))),
            )
            .child(toggle(
                "follow-topic",
                follow,
                form.follow,
                false,
                move |on| form.follow.set(on),
            ))
            .into_element()
    }))
}
