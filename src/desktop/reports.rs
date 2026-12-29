//! Reports, beside the chat: the ones a bot has, one to read, one being written. What is open and
//! what is being written live above the conversation, which scrolls its messages out of the tree.

use std::sync::Arc;

use gen_ui_nsh::{SurfaceProjection, gen_ui_surface};
use nsh_base::rich_editor::{
    commands::{command, toggle_mark},
    extensions::{history, markdown::markdown, starter},
    formats::{DocFormat, MarkdownFormat},
    state::{EditorState, EditorStateConfig},
    view::{EditorSession, NodeViews, rich_editor},
};
use nsh_core::element::{LinkedSignal, linked_signal};
use nsh_core::prelude::*;
use nsh_design::{
    ButtonSize, ButtonVariant, TabsValue, button, dropdown_menu, dropdown_menu_item, icon, input,
    tabs, tabs_list, tabs_trigger, toast_error, toast_info,
};
use serde_json::json;

use super::browser::host::Browsers;
use super::nav::Nav;
use super::settings::clear;
use crate::board::BoardAction;
use crate::board::reports::plugin::{Request, Target};
use crate::board::reports::surface::Surface;
use crate::board::reports::{Change, Data, Draft, Report};
use crate::connectors::documents::{self, Format};
use crate::connectors::{Provider, State};
use crate::store::{BokiStore, ThreadStatus};
use crate::trf;
use crate::ui::{
    Line, bar_title, btn, caption, empty_pane, form_dialog, form_field, icon_btn, icon_tile,
    inset_bar, label, line_row, notice, page_title, primary_btn, quiet_btn, row_text, say,
    text_area, text_input, thread_look, tr,
};

#[derive(Clone, PartialEq)]
enum Screen {
    Library,
    Reader(String),
    Editor,
}
type Chips = std::collections::HashMap<String, Vec<Arc<Report>>>;
#[derive(Clone, Copy)]
pub struct Desk {
    store: BokiStore,
    screen: LinkedSignal<Option<Screen>>,
    chips: Memo<Chips>,
    tab: Signal<bool>,
    query: Signal<SharedString>,
    reader: Stored<gen_ui_nsh::ReaderStateHandle>,
    block: Signal<Option<String>>,
    table: Signal<String>,
    work: Stored<Option<Report>>,
    session: Stored<Option<EditorSession>>,
    title: Signal<SharedString>,
    date: Signal<SharedString>,
    data: Signal<Option<Arc<Data>>>,
    waiting: Signal<Option<String>>,
    reopen: Signal<bool>,
    owner: Owner,
}
impl Desk {
    pub fn install(store: BokiStore) -> Self {
        let tid = computed(move || store.read(|s| s.active_thread_id.clone()));
        let documents = computed(move || store.read(|s| s.board.reports.items.clone()));
        let desk = Self {
            store,
            screen: linked_signal(move || {
                let _ = tid.get();
                None
            }),
            chips: computed(move || {
                let thread = tid.get();
                let mut chips = Chips::new();
                documents.with(|rows| {
                    for row in rows {
                        if row.thread == thread.as_ref()
                            && let Some(key) = &row.origin
                        {
                            chips.entry(key.clone()).or_default().push(row.clone());
                        }
                    }
                });
                chips
            }),
            tab: signal(false),
            query: signal(SharedString::default()),
            reader: stored(gen_ui_nsh::ReaderStateHandle::new()),
            block: signal(None),
            table: signal(String::new()),
            work: stored(None),
            session: stored(None),
            title: signal(SharedString::default()),
            date: signal(SharedString::default()),
            data: signal(None),
            waiting: signal(None),
            reopen: signal(false),
            owner: Owner::current(),
        };
        provide_context(desk);
        desk
    }
    pub fn editing(self) -> bool {
        matches!(self.screen.get_untracked(), Some(Screen::Editor))
    }
    pub fn visible(self) -> bool {
        self.screen.with(Option::is_some)
    }
    pub fn hide(self) {
        self.screen.set(None)
    }
    pub fn toggle(self) {
        if self.visible_now() {
            self.hide();
        } else {
            self.library();
        }
    }
    fn visible_now(self) -> bool {
        self.screen.get_untracked().is_some()
    }
    fn library(self) {
        self.screen.set(Some(Screen::Library));
    }
    fn discard(self) {
        self.session.replace(None);
        self.work.replace(None);
        self.reopen.set(false);
        self.library();
    }
    fn show(self, id: String) {
        self.table.set(String::new());
        self.tab.set(false);
        self.query.set(SharedString::default());
        self.screen.set(Some(Screen::Reader(id)))
    }
    pub fn receipt(self, id: Option<&str>) {
        if let Some(waiting) = self.waiting.get_untracked() {
            self.waiting.set(None);
            if id == Some(&waiting) {
                let active = self.work.with(|doc| {
                    doc.as_ref().is_some_and(|r| {
                        self.store
                            .read_untracked(|state| state.active_thread_id.as_ref() == r.thread)
                    })
                });
                self.work.replace(None);
                self.session.replace(None);
                self.reopen.set(false);
                if active && self.editing() {
                    self.show(waiting);
                }
            }
        }
    }
    fn edit(self, report: Report) {
        self.open_editor(report, None)
    }
    fn open_editor(self, mut report: Report, block: Option<String>) {
        if self.reopen.get_untracked() {
            if self
                .work
                .with(|w| w.as_ref().is_some_and(|r| r.thread == report.thread))
            {
                self.screen.set(Some(Screen::Editor))
            }
            toast_info(tr("reports.draftFirst"));
            return;
        }
        if let Some(id) = &block {
            let Some(e) = report.layout.as_ref().and_then(|s| s.spec.element(id)) else {
                return;
            };
            let (title, body) = match e.kind.as_str() {
                "section" => ("heading", "description"),
                "report_root" => ("title", "subtitle"),
                _ => ("title", e.prose().unwrap_or_default()),
            };
            report.draft = Draft {
                title: e.get(title).to_string(),
                markdown: e.get(body).to_string(),
                ..Default::default()
            };
        }
        let schema = starter::schema();
        let mut plugins = markdown(Default::default());
        plugins.extend(starter::plugins(&schema));
        let Ok(doc) = MarkdownFormat::default().parse(&schema, &report.draft.markdown) else {
            toast_error(tr("reports.cantOpen"));
            return;
        };
        let Ok(state) =
            EditorState::create(EditorStateConfig::new(schema).doc(doc).plugins(plugins))
        else {
            toast_error(tr("reports.cantOpen"));
            return;
        };
        let session = EditorSession::new(state, NodeViews::new());
        self.block.set(block);
        self.title.set(report.draft.title.clone().into());
        self.date.set(report.draft.as_of.clone().into());
        self.data.set(report.draft.data.clone().map(Arc::new));
        self.session.replace(Some(session));
        self.work.replace(Some(report));
        self.reopen.set(true);
        self.screen.set(Some(Screen::Editor));
    }
    fn create(self, origin: Option<String>, markdown: String) {
        let Ok(id) = super::nav::new_id("report") else {
            toast_error(tr("reports.cantOpen"));
            return;
        };
        let thread = self
            .store
            .read_untracked(|s| s.active_thread_id.to_string());
        self.edit(Report {
            layout: None,
            id,
            bot: String::new(),
            thread,
            origin,
            rev: 0,
            draft: Draft {
                markdown,
                ..Default::default()
            },
        });
    }
    fn send(self, c: Change) {
        self.store.board_action(BoardAction::Report(Box::new(c)))
    }
    fn commit(self) {
        let Some(r) = self.work.with(|v| v.clone()) else {
            return;
        };
        let Some(session) = self.session.with(|v| v.clone()) else {
            return;
        };
        let edit = session.state();
        let writer = MarkdownFormat::default();
        if !writer.losses(edit.doc()).is_empty() {
            toast_error(tr("reports.tooFancy"));
            return;
        }
        let Ok(markdown) = writer.serialize(edit.doc()) else {
            toast_error(tr("reports.cantSave"));
            return;
        };
        let draft = Draft {
            title: self.title.get_untracked().trim().to_owned(),
            as_of: self.date.get_untracked().trim().to_owned(),
            markdown,
            data: self.data.get_untracked().as_deref().cloned(),
        };
        self.waiting.set(Some(r.id.clone()));
        if let Some(element) = self.block.get_untracked() {
            self.send(Change::EditBlock {
                id: r.id,
                element,
                base: r.rev,
                heading: draft.title,
                body: draft.markdown,
            });
            return;
        }
        self.send(Change::Save {
            thread: r.thread,
            id: r.id,
            origin: r.origin,
            base: r.rev,
            draft,
        })
    }
    fn resume(self) {
        let Some(doc) = self.work.with(|v| v.clone()) else {
            return;
        };
        if self
            .store
            .read_untracked(|s| s.active_thread_id.as_ref() == doc.thread)
        {
            self.screen.set(Some(Screen::Editor))
        } else {
            self.store.select_thread(&doc.thread);
            self.owner.run(|| {
                spawn(async move {
                    next_frame().await;
                    self.screen.set(Some(Screen::Editor))
                })
            });
        }
    }
    fn import(self) {
        let prompt = file_dialog()
            .filter(FileFilter::new("CSV", ["csv"]))
            .open_file();
        let Some(id) = self.work.with(|v| v.as_ref().map(|r| r.id.clone())) else {
            return;
        };
        self.owner.run(|| {
            spawn(async move {
                let Ok(Some(path)) = prompt.await else { return };
                let parsed = blocking(move || Data::read_csv(&path).ok()).await;
                if !self.work.with(|r| r.as_ref().is_some_and(|v| v.id == id)) {
                    return;
                }
                match parsed {
                    Ok(Some(d)) => self.data.set(Some(Arc::new(d))),
                    _ => {
                        toast_error(tr("reports.badTable"));
                    }
                }
            })
        });
    }
}

/// The reports made from this answer.
pub fn chips(key: Memo<String>) -> impl IntoElement {
    let desk = use_context::<Desk>().expect("desktop report scope");
    let made = computed(move || key.with(|key| desk.chips.with(|chips| chips.get(key).cloned())));
    dynamic(move || {
        let made = made.get();
        view().app_class("flex-row flex-wrap gap-1.5").children(
            made.unwrap_or_default().into_iter().map(|r| {
                let id = r.id.clone();
                button()
                    .test_id("report-chip")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .app_class("max-w-80")
                    .on_press(move |_: &()| desk.show(id.clone()))
                    .child(icon().name("file-text").size(14.0))
                    .child(text(r.draft.title.clone()).app_class("min-w-0 shrink line-clamp-1"))
            }),
        )
    })
}

/// Makes a report from an answer.
pub fn create_btn(key: Memo<String>, words: Memo<SharedString>) -> impl IntoElement {
    let desk = use_context::<Desk>().expect("desktop report scope");
    icon_btn(
        "report-from-reply",
        "file-plus-2",
        "reports.fromReply",
        false,
        move || desk.create(Some(key.get_untracked()), words.get_untracked().to_string()),
    )
}

fn table_facts(rows: usize, as_of: &str) -> SharedString {
    let mut facts = Vec::new();
    if !as_of.is_empty() {
        facts.push(trf!("reports.asOf", date = as_of).to_string());
    }
    if rows > 0 {
        facts.push(trf!("reports.rows", count = rows).to_string());
    }
    facts.join(" · ").into()
}

fn facts(r: &Report) -> SharedString {
    table_facts(
        r.draft.data.as_ref().map_or(0, |t| t.rows.len()),
        &r.draft.as_of,
    )
}

pub fn panel(nav: Nav) -> impl IntoElement {
    let desk = nav.reports;
    view()
        .test_id("report-panel")
        .app_class("min-w-0 flex-1")
        .child(dynamic(move || match desk.screen.get() {
            Some(Screen::Editor) => untracked(move || editor(nav)),
            Some(Screen::Reader(id)) => reader(nav, id).into_element(),
            _ => library(nav).into_element(),
        }))
}

fn close_btn(desk: Desk) -> impl IntoElement {
    icon_btn("report-close", "x", "action.close", false, move || {
        desk.hide();
    })
}

fn back_btn(desk: Desk) -> impl IntoElement {
    icon_btn(
        "reports-back",
        "chevron-left",
        "action.back",
        false,
        move || desk.library(),
    )
}

// The library

fn library(nav: Nav) -> impl IntoElement {
    let desk = nav.reports;
    let reports = computed(move || {
        let Some(bot) = nav.active() else {
            return Vec::new();
        };
        nav.board.with(|b| {
            let pinned = b.reports.pins.get(&bot.id);
            let mut list: Vec<_> = b
                .reports
                .items
                .iter()
                .rev()
                .filter(|r| r.bot == bot.id)
                .map(|r| (r.clone(), pinned.is_some_and(|p| p.contains(&r.id))))
                .collect();
            list.sort_by_key(|(_, pinned)| !pinned);
            list
        })
    });
    let none = computed(move || reports.with(Vec::is_empty));
    let new = move || desk.create(None, String::new());
    view()
        .app_class("flex-1")
        .child(
            inset_bar()
                .test_id("reports-bar")
                .child(bar_title(move || tr("reports.title")))
                .child(icon_btn(
                    "report-new",
                    "plus",
                    "reports.new",
                    move || nav.busy(),
                    new,
                ))
                .child(close_btn(desk)),
        )
        .child(when(
            move || desk.reopen.get(),
            move || {
                view().app_class("px-3 pt-3").child(notice(
                    "report-draft",
                    "pencil",
                    false,
                    move || tr("reports.draft"),
                    quiet_btn(
                        "resume-draft",
                        move || tr("reports.resume"),
                        false,
                        move || desk.resume(),
                    ),
                ))
            },
        ))
        .child(dynamic(move || {
            if none.get() {
                return untracked(|| empty_pane("files", "reports.empty").into_element());
            }
            let list = move || {
                let reports = reports.get();
                view()
                    .app_class("gap-0.5 p-2")
                    .children(reports.into_iter().map(|(r, pinned)| {
                        let id = r.id.clone();
                        let detail = facts(&r);
                        line_row(
                            "report-item",
                            Line {
                                title: computed(move || r.draft.title.clone().into()),
                                detail: computed(move || detail.clone()),
                                look: computed(|| thread_look(ThreadStatus::Idle)),
                                unread: computed(|| false),
                                selected: computed(|| false),
                            },
                            false,
                            icon_tile(if pinned { "star" } else { "file-text" }),
                            view(),
                            move || desk.show(id.clone()),
                        )
                    }))
            };
            untracked(|| {
                scroll()
                    .app_class("flex-1")
                    .child(dynamic(list))
                    .into_element()
            })
        }))
}

// Writing

fn editor(nav: Nav) -> AnyElement {
    let desk = nav.reports;
    let Some(session) = desk.session.with(|v| v.clone()) else {
        return view().into_element();
    };
    let schema = session.state().schema().clone();
    let block = desk.block.get_untracked();
    let whole = block.is_none();
    let needs_title = desk.work.with(|r| {
        block
            .as_ref()
            .and_then(|id| r.as_ref()?.layout.as_ref()?.spec.element(id))
            .is_none_or(|e| e.kind != "narrative")
    });
    let saving = move || nav.busy() || desk.waiting.with(Option::is_some);
    let mut tools = view().app_class("flex-row items-center gap-1 border-b border-border p-1");
    let marks = [
        ("report-bold", "bold", "reports.bold", "bold"),
        ("report-italic", "italic", "reports.italic", "italic"),
    ]
    .into_iter()
    .filter_map(|(id, glyph, label, mark)| {
        Some((
            id,
            glyph,
            label,
            toggle_mark(schema.mark_type(mark)?, None, true),
        ))
    });
    let steps = [
        (
            "report-undo",
            "undo-2",
            "reports.undo",
            command(history::undo),
        ),
        (
            "report-redo",
            "redo-2",
            "reports.redo",
            command(history::redo),
        ),
    ];
    for (id, glyph, label, run) in marks.chain(steps) {
        let editor = session.clone();
        tools = tools.child(icon_btn(id, glyph, label, false, move || {
            editor.run(&run);
        }));
    }
    view()
        .test_id("report-editor")
        .app_class("flex-1")
        .child(
            inset_bar()
                .child(back_btn(desk))
                .child(bar_title(move || tr("reports.editing")))
                .child(btn(
                    "report-discard",
                    move || tr("reports.discard"),
                    ButtonVariant::Ghost,
                    saving,
                    move || desk.discard(),
                ))
                .child(primary_btn(
                    "report-save",
                    move || tr("action.save"),
                    move || saving() || (needs_title && desk.title.with(|t| t.trim().is_empty())),
                    move || desk.commit(),
                )),
        )
        .child(
            view()
                .app_class("min-h-0 flex-1 gap-3 p-4")
                .child(needs_title.then(|| {
                    text_input(
                        "report-title",
                        "reports.name",
                        "reports.name",
                        false,
                        desk.title,
                    )
                    .into_element()
                }))
                .child(whole.then(|| {
                    view()
                        .app_class("flex-row items-center gap-2")
                        .child(view().app_class("min-w-0 flex-1").child(text_input(
                            "report-date",
                            "reports.date",
                            "reports.date",
                            true,
                            desk.date,
                        )))
                        .child(quiet_btn(
                            "report-import",
                            move || tr("reports.addTable"),
                            false,
                            move || desk.import(),
                        ))
                        .into_element()
                }))
                .child(dynamic(move || {
                    let Some(data) = desk.data.get() else {
                        return view().into_element();
                    };
                    view()
                        .app_class("flex-row items-center gap-3 rounded-lg bg-muted px-3 py-2")
                        .child(icon().name("grid-2x2").size(16.0))
                        .child(row_text(
                            SharedString::from(data.name.clone()),
                            table_facts(data.rows.len(), ""),
                        ))
                        .child(icon_btn(
                            "remove-csv",
                            "x",
                            "action.remove",
                            false,
                            move || desk.data.set(None),
                        ))
                        .into_element()
                }))
                .child(
                    view()
                        .app_class("min-h-0 flex-1 overflow-hidden rounded-lg border border-input")
                        .child(tools)
                        .child(
                            view().app_class("min-h-0 flex-1 p-3").child(
                                rich_editor()
                                    .test_id("report-body")
                                    .editor(session)
                                    .size_full(),
                            ),
                        ),
                ),
        )
        .into_element()
}

// Reading

fn reader(nav: Nav, id: String) -> impl IntoElement {
    let desk = nav.reports;
    let shown = computed(move || {
        nav.board.with(|b| {
            let report = b.reports.items.iter().find(|r| r.id == id)?.clone();
            let pinned = b
                .reports
                .pins
                .get(&report.bot)
                .is_some_and(|ids| ids.contains(&report.id));
            Some((report, pinned))
        })
    });
    dynamic(move || match shown.get() {
        Some((report, pinned)) => {
            untracked(move || report_view(nav, report, pinned).into_element())
        }
        None => view()
            .app_class("flex-1")
            .child(
                inset_bar()
                    .child(back_btn(desk))
                    .child(bar_title(move || tr("reports.title")))
                    .child(close_btn(desk)),
            )
            .child(empty_pane("file-text", "reports.cantOpen"))
            .into_element(),
    })
}

fn report_view(nav: Nav, report: Arc<Report>, pinned: bool) -> impl IntoElement {
    let desk = nav.reports;
    let pin = report.id.clone();
    let has_table = report.draft.data.is_some();
    let has_data = has_table
        || report
            .layout
            .as_ref()
            .is_some_and(|s| !s.sources.is_empty());
    let board = (has_table && report.layout.is_none()).then(|| {
        let (id, base) = (report.id.clone(), report.rev);
        icon_btn(
            "report-dashboard",
            "layout-dashboard",
            "reports.dashboard",
            move || nav.busy(),
            move || {
                desk.send(Change::Dashboard {
                    id: id.clone(),
                    base,
                });
            },
        )
        .into_element()
    });
    let attach = (!has_table && report.layout.as_ref().is_none_or(Surface::simple))
        .then(|| plugin_data(nav, &report).into_element());
    let titled = report.layout.is_none();
    let title = SharedString::from(report.draft.title.clone());
    let facts = facts(&report);
    view()
        .app_class("flex-1")
        .child(
            inset_bar()
                .child(back_btn(desk))
                .child(view().app_class("flex-1"))
                .child(
                    icon_btn(
                        "report-pin",
                        "star",
                        if pinned { "topics.unpin" } else { "topics.pin" },
                        move || nav.busy(),
                        move || {
                            desk.send(Change::Pin {
                                id: pin.clone(),
                                pinned: !pinned,
                            });
                        },
                    )
                    .active(pinned),
                )
                .child(board)
                .child(edit_menu(nav, report.clone()))
                .child(export(desk, report.clone()))
                .child(close_btn(desk)),
        )
        .child(
            view()
                .app_class("gap-3 px-5 pt-5")
                .child(titled.then(|| page_title(title).into_element()))
                .child((!facts.is_empty()).then(|| caption(facts).into_element()))
                .child(has_data.then(|| data_controls(desk).into_element())),
        )
        .child(
            scroll().app_class("flex-1").child(
                view()
                    .app_class("gap-4 px-5 py-4")
                    .child(report_body(nav, report))
                    .child(attach),
            ),
        )
}

/// Puts a table from one of the bot's plugins in a report that has none yet.
fn plugin_data(nav: Nav, report: &Report) -> impl IntoElement {
    let bot = report.bot.clone();
    let (id, base) = (report.id.clone(), report.rev);
    let choices = computed(move || {
        nav.board.with(|board| {
            let allowed = board.automation.tools.get(&bot);
            board
                .reports
                .plugin_tools
                .iter()
                .filter(|t| allowed.and_then(|tools| tools.get(&t.server)) == Some(&t.url))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let open = signal(false);
    let options = signal(false);
    let target = signal(None::<Target>);
    let ask = signal(SharedString::default());
    let place = signal(SharedString::default());
    let pick = move |choice: &Target| {
        // What was typed stays for another try with the same tool.
        if target.with_untracked(|t| t.as_ref() != Some(choice)) {
            clear(&[ask, place]);
            options.set(false);
            target.set(Some(choice.clone()));
        }
        open.set(true);
    };
    // What the fields ask for, or what is wrong with them.
    let request = computed(move || {
        let typed = ask.get();
        let input = if typed.trim().is_empty() {
            serde_json::Map::new()
        } else {
            serde_json::from_str(&typed).map_err(|_| tr("reports.badAsk"))?
        };
        let place = place.get();
        let place = place.trim();
        let request = Request {
            target: target.get().ok_or_else(SharedString::default)?,
            input,
            pointer: (!place.is_empty()).then(|| place.to_owned()),
        };
        request.validate().map_err(|err| say(&err.to_string()))?;
        Ok::<_, SharedString>(request)
    });
    let add = move || {
        if let Ok(request) = request.get_untracked() {
            nav.reports.send(Change::AttachPlugin {
                id: id.clone(),
                base,
                request,
            });
        }
    };
    when(
        move || choices.with(|c| !c.is_empty()),
        move || {
            view()
                .app_class("flex-row")
                .child(dynamic(move || {
                    let mut menu = dropdown_menu().trigger(
                        button()
                            .test_id("report-add-source")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .disabled(move || nav.busy())
                            .child(icon().name("plus").size(14.0))
                            .child(text(move || tr("reports.addData"))),
                    );
                    for choice in choices.get() {
                        menu = menu.child(
                            dropdown_menu_item()
                                .label(format!("{} · {}", choice.plugin, choice.tool))
                                .on_select(move |_: &()| pick(&choice)),
                        );
                    }
                    menu
                }))
                .child(form_dialog(
                    "report-source-dialog",
                    "reports.addDataTitle",
                    open,
                    ("report-source-run", "reports.addDataDo"),
                    move || nav.busy() || request.with(Result::is_err),
                    add.clone(),
                    view()
                        .app_class("gap-4")
                        .child(label(move || {
                            SharedString::from(target.with(|t| {
                                t.as_ref()
                                    .map(|t| format!("{} · {}", t.plugin, t.tool))
                                    .unwrap_or_default()
                            }))
                        }))
                        .child(
                            when(
                                move || options.get(),
                                move || {
                                    view()
                                        .app_class("gap-4")
                                        .child(form_field(
                                            "reports.ask",
                                            text_area(
                                                "report-plugin-arguments",
                                                "reports.ask",
                                                "{}",
                                                ask,
                                            ),
                                        ))
                                        .child(form_field(
                                            "reports.place",
                                            text_input(
                                                "report-plugin-pointer",
                                                "reports.place",
                                                "/tables/0",
                                                true,
                                                place,
                                            ),
                                        ))
                                        .child(when(
                                            move || request.with(Result::is_err),
                                            move || {
                                                caption(move || {
                                                    request.with(|r| {
                                                        r.as_ref()
                                                            .err()
                                                            .cloned()
                                                            .unwrap_or_default()
                                                    })
                                                })
                                            },
                                        ))
                                },
                            )
                            .otherwise(move || {
                                view().app_class("flex-row").child(quiet_btn(
                                    "report-source-options",
                                    move || tr("reports.askMore"),
                                    false,
                                    move || options.set(true),
                                ))
                            }),
                        ),
                ))
        },
    )
}

/// The report or the numbers behind it, and a search over them.
fn data_controls(desk: Desk) -> impl IntoElement {
    let side = |id: &'static str, value: &'static str, label: &'static str| {
        tabs_trigger()
            .test_id(id)
            .value(value)
            .child(text(move || tr(label)))
    };
    view()
        .app_class("flex-row items-center gap-3")
        .child(
            tabs()
                .value(move || {
                    TabsValue::Controlled(Some(
                        if desk.tab.get() { "data" } else { "report" }.into(),
                    ))
                })
                .on_value_change(move |v: &SharedString| desk.tab.set(v.as_ref() == "data"))
                .child(
                    tabs_list()
                        .child(side("reader-report", "report", "reports.one"))
                        .child(side("reader-data", "data", "reports.data")),
                ),
        )
        .child(
            view().app_class("min-w-0 flex-1").child(
                input()
                    .test_id("report-filter")
                    .accessibility_label(move || Some(tr("reports.filter")))
                    .placeholder(move || Some(tr("reports.filter")))
                    .value(move || Some(desk.query.get()))
                    .on_change(move |s: &SharedString| desk.query.set(s.clone())),
            ),
        )
}

/// Rows of a table shown at once.
const PAGE: usize = 50;

fn report_body(nav: Nav, report: Arc<Report>) -> impl IntoElement {
    let desk = nav.reports;
    let page = linked_signal(move || {
        let _ = (desk.query.get(), desk.table.get());
        0usize
    });
    dynamic(move || {
        let query = desk.query.get();
        let data = desk.tab.get();
        if report.layout.is_some() && !data {
            return dashboard(desk, report.clone(), &query).into_element();
        }
        let mut part = filtered(desk, &report, &query);
        let count = part.draft.data.as_ref().map_or(0, |d| d.rows.len());
        let pages = count.div_ceil(PAGE);
        let at = page.get().min(pages.saturating_sub(1));
        if pages > 1
            && let Some(d) = Arc::make_mut(&mut part).draft.data.as_mut()
        {
            d.rows = d
                .rows
                .drain(at * PAGE..((at + 1) * PAGE).min(count))
                .collect();
        }
        let nothing = count == 0 && part.draft.data.is_some();
        view()
            .app_class("gap-3")
            .child(data.then(|| sources(nav, &report).into_element()))
            .child(
                (!data || part.draft.data.is_some()).then(|| content(&part, data).into_element()),
            )
            .child((pages > 1).then(|| {
                view()
                    .app_class("flex-row items-center justify-center gap-2")
                    .child(icon_btn(
                        "report-prev",
                        "chevron-left",
                        "reports.previous",
                        at == 0,
                        move || page.set(at.saturating_sub(1)),
                    ))
                    .child(caption(format!("{} / {pages}", at + 1)))
                    .child(icon_btn(
                        "report-next",
                        "chevron-right",
                        "reports.next",
                        at + 1 >= pages,
                        move || page.set(at + 1),
                    ))
                    .into_element()
            }))
            .child(nothing.then(|| caption(move || tr("reports.noData")).into_element()))
            .into_element()
    })
}

fn content(r: &Report, only_data: bool) -> impl IntoElement + use<> {
    let mut ids = vec![];
    let mut items = vec![];
    if !only_data {
        ids.push("body");
        items.push(json!({"id":"body","component":"Narrative","text":r.draft.markdown}));
    }
    if let Some(data) = &r.draft.data {
        ids.push("table");
        items.push(json!({"id":"table","component":"Table","title":data.name,
          "columns":data.columns.iter().map(|s|json!({"label":data.header(s)})).collect::<Vec<_>>(),
          "rows":data.rows.iter().map(|row|row.iter().map(|s|json!({"valueText":s})).collect::<Vec<_>>()).collect::<Vec<_>>() }));
    }
    items.insert(0, json!({"id":"root","component":"Column","children":ids}));
    let model = json!({"version":"1.0","createSurface":{"surfaceId":r.id,"catalogId":"aimpact-inc/gen-ui/standard/v1","components":items,"dataModel":{}}});
    gen_ui_surface()
        .bot_id(SharedString::from(r.bot.clone()))
        .item_key(SharedString::from(r.id.clone()))
        .surface(Some(model))
        .projection(Some(SurfaceProjection {
            rev: r.rev,
            accepted_actions: vec![],
        }))
        .strings(Some(gen_ui_nsh::StandardStrings {
            ai_interpretation: tr("reports.summary"),
            no_value: tr("reports.noData"),
            ..Default::default()
        }))
        .actions_enabled(false)
}
fn filtered(desk: Desk, report: &Arc<Report>, query: &str) -> Arc<Report> {
    if let Some(surface) = &report.layout {
        let selection = selection(desk, report, surface);
        let mut out = (**report).clone();
        if desk.tab.get_untracked() {
            let table = desk.table.get();
            let selected = surface
                .tables(&selection, query)
                .into_iter()
                .find(|(id, _)| table.is_empty() || table == *id);
            out.draft.data = selected.map(|(id, d)| {
                out.id = format!("{}#{}", report.id, id);
                d
            });
            out.draft.markdown.clear();
        } else {
            out.draft = surface.project(&selection, query);
        }
        return Arc::new(out);
    }
    if query.is_empty() {
        return report.clone();
    }
    let mut r = report.clone();
    if let Some(d) = report.draft.data.as_ref() {
        Arc::make_mut(&mut r).draft.data = Some(d.filtered(query));
    }
    r
}
fn selection(desk: Desk, r: &Report, s: &Surface) -> gen_ui_core::visibility::FilterSelection {
    let id = desk.reader.with(|h| h.id());
    s.reader_selection(&id, &r.bot, &r.id)
}
fn edit_menu(nav: Nav, r: Arc<Report>) -> AnyElement {
    let desk = nav.reports;
    let Some(s) = &r.layout else {
        return icon_btn(
            "report-edit",
            "pencil",
            "reports.edit",
            move || nav.busy(),
            move || desk.edit((*r).clone()),
        )
        .into_element();
    };
    let mut menu = dropdown_menu().trigger(
        button()
            .test_id("report-edit")
            .size(ButtonSize::IconSm)
            .variant(ButtonVariant::Ghost)
            .accessibility_label(move || Some(tr("reports.edit")))
            .child(icon().name("pencil").size(16.0)),
    );
    for e in &s.spec.elements {
        let preview = match e.kind.as_str() {
            "report_root" | "callout" => e.get("title"),
            "section" => e.get("heading"),
            "narrative" => e.get("markdown"),
            _ => continue,
        };
        let id = e.id.clone();
        let report = r.clone();
        let label = preview
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(32)
            .collect::<String>();
        menu = menu.child(
            dropdown_menu_item()
                .label(label)
                .on_select(move |_: &()| desk.open_editor((*report).clone(), Some(id.clone()))),
        );
    }
    menu.into_element()
}

fn export(desk: Desk, r: Arc<Report>) -> impl IntoElement {
    dynamic(move || {
        let data = desk.tab.get();
        let mut menu = dropdown_menu().trigger(
            button()
                .test_id("report-export")
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconSm)
                .accessibility_label(move || Some(tr("reports.export")))
                .child(icon().name("download").size(16.0)),
        );
        let kinds: &[(&str, &str)] = if data {
            &[("CSV", "csv")]
        } else {
            &[("PDF", "pdf"), ("HTML", "html"), ("Markdown", "md")]
        };
        for &(label, ext) in kinds {
            let report = r.clone();
            menu = menu.child(dropdown_menu_item().label(label).on_select(move |_: &()| {
                local(filtered(desk, &report, &desk.query.get_untracked()), ext);
            }));
        }
        for (p, state) in desk.store.read(|s| s.connections.clone()) {
            if !matches!(state, State::Connected { .. })
                || !p.documents()
                || data && !matches!(p, Provider::Google | Provider::OneDrive)
            {
                continue;
            }
            let report = r.clone();
            menu = menu.child(dropdown_menu_item().label(say(p.title())).on_select(
                move |_: &()| {
                    super::apps::save_report(
                        p,
                        filtered(desk, &report, &desk.query.get_untracked()),
                        if data { Format::Csv } else { Format::Report },
                    );
                },
            ));
        }
        menu
    })
}

fn local(r: Arc<Report>, ext: &'static str) {
    let name = if documents::valid_title(&r.draft.title) {
        &r.draft.title
    } else {
        "Report"
    };
    let answer = file_dialog()
        .file_name(format!("{name}.{ext}"))
        .filter(FileFilter::new(ext, [ext]))
        .save_file();
    let owner = use_context::<Desk>().unwrap().owner;
    let browsers = use_context::<Browsers>();
    owner.run(|| {
        spawn(async move {
            let Ok(Some(path)) = answer.await else { return };
            let written = background(async move {
                let dir = byok_platform::directory::Directory::open(path.parent()?).ok()?;
                let leaf = std::path::Path::new(path.file_name()?);
                let seen = match dir.open_file(leaf) {
                    Ok(file) => Some(byok_platform::directory::FileVersion::of(&file).ok()?),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    _ => return None,
                };
                let data = match ext {
                    "csv" => r.draft.data.as_ref()?.csv().ok()?,
                    "html" => r.draft.html().into_bytes(),
                    "pdf" => super::browser::host::print_report(&browsers?, &r.draft.html())
                        .await
                        .ok()?,
                    _ => r.draft.render().into_bytes(),
                };
                dir.replace_file(leaf, &data, seen).ok()?;
                dir.sync().ok()?;
                Some(())
            })
            .await;
            if matches!(written, Ok(Some(()))) {
                toast_info(tr("reports.exported"));
            } else {
                toast_error(tr("reports.exportFailed"));
            }
        })
    });
}

fn dashboard(desk: Desk, r: Arc<Report>, q: &str) -> impl IntoElement + use<> {
    let s = r.layout.as_ref().unwrap();
    let model = s.model(&r.id, q);
    gen_ui_surface()
        .bot_id(SharedString::from(r.bot.clone()))
        .item_key(SharedString::from(r.id.clone()))
        .reader_state_id(Some(desk.reader.with(|v| v.id())))
        .surface(Some(model))
        .projection(Some(SurfaceProjection {
            rev: r.rev,
            accepted_actions: vec![],
        }))
        .strings(Some(gen_ui_nsh::StandardStrings {
            ai_interpretation: tr("reports.summary"),
            no_value: tr("reports.noData"),
            block_failed: tr("reports.refreshFailed"),
            block_degraded: tr("reports.refreshSpent"),
            retry: tr("action.retry"),
            ..Default::default()
        }))
        .actions_enabled(false)
        .on_retry(move |ev: &gen_ui_nsh::SurfaceRetryEvent| {
            if ev.item_key.as_ref() != r.id
                || ev.bot_id.as_ref() != r.bot
                || ev.surface_id.as_ref() != r.id
            {
                return;
            }
            let s = r.layout.as_ref().unwrap();
            if let Some(e) = s
                .spec
                .elements
                .iter()
                .find(|e| s.mapped(&e.id) == ev.component_id.as_ref())
                && s.retryable(&e.id).is_some()
            {
                desk.send(Change::Refresh {
                    id: r.id.clone(),
                    element: e.id.clone(),
                    base: r.rev,
                })
            }
        })
}
/// The tables behind a report: which one to look at, and the way to bring it up to date.
fn sources(nav: Nav, r: &Report) -> impl IntoElement + use<> {
    let desk = nav.reports;
    let add = |element: String, d: &Data, attempts: u8, failed: bool, selected: bool| {
        let mut line = view().app_class("flex-row flex-wrap items-center gap-1.5");
        if r.layout.is_some() {
            let choice = element.clone();
            line = line.child(
                button()
                    .test_id("report-table")
                    .size(ButtonSize::Sm)
                    .variant(if selected {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .on_press(move |_: &()| desk.table.set(choice.clone()))
                    .child(text(d.caption()).app_class("min-w-0 shrink line-clamp-1")),
            );
        }
        if d.refreshable() {
            let (id, base) = (r.id.clone(), r.rev);
            let spent = attempts >= MAX_REFRESHES;
            if failed {
                line = line.child(caption(move || {
                    tr(if spent {
                        "reports.refreshSpent"
                    } else {
                        "reports.refreshFailed"
                    })
                }));
            }
            line = line.child(
                button()
                    .test_id(&format!("report-refresh-{element}"))
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::Outline)
                    .disabled(move || nav.busy() || spent)
                    .on_press(move |_: &()| {
                        desk.send(Change::Refresh {
                            id: id.clone(),
                            base,
                            element: element.clone(),
                        });
                    })
                    .child(icon().name("refresh-cw").size(14.0))
                    .child(text(move || tr("reports.refresh"))),
            );
        }
        line
    };
    let mut rows = view().app_class("gap-1");
    if let Some(s) = &r.layout {
        let visible = s.spec.visible(&selection(desk, r, s));
        let mut first = true;
        for e in s
            .spec
            .elements
            .iter()
            .filter(|e| e.data() && visible.contains(&e.id))
        {
            let slot = &s.sources[e.get("sourceId")];
            let chosen = desk.table.get();
            let failed = slot.status != gen_ui_host::upgrade::BlockStatus::Ready;
            rows = rows.child(add(
                e.id.clone(),
                &slot.data,
                slot.attempts,
                failed,
                chosen == e.id || (chosen.is_empty() && first && !failed),
            ));
            if !failed {
                first = false;
            }
        }
    } else if let Some(d) = r.draft.data.as_ref() {
        rows = rows.child(add("table".into(), d, 0, false, true));
    }
    rows
}

/// How often a table that does not load may be asked for again.
const MAX_REFRESHES: u8 = 4;
