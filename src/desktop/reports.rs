//! Report selection and editing live above the virtualized conversation.
use super::team::Nav;
use crate::{
    board::{
        BoardAction,
        reports::{Change, Data, Draft, Report},
    },
    connectors::{
        Provider, State,
        documents::{self, Format},
    },
    store::BokiStore,
    ui::{locale::l, *},
};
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
    ButtonSize, ButtonVariant, TabsValue, button, dropdown_menu, dropdown_menu_item, icon, tabs,
    tabs_list, tabs_trigger, toast_error, toast_info,
};
use serde_json::json;
use std::sync::Arc;

#[derive(Clone, PartialEq)]
enum Screen {
    Library,
    Reader(String),
    Editor,
}
type Chips = std::collections::HashMap<String, Vec<Arc<Report>>>;
#[derive(Clone, Copy)]
pub(super) struct Desk {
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
    fn library(self) {
        self.screen.set(Some(Screen::Library))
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
            toast_info(l("Finish the open report draft first."));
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
            toast_error(l("Cannot open this report."));
            return;
        };
        let Ok(state) =
            EditorState::create(EditorStateConfig::new(schema).doc(doc).plugins(plugins))
        else {
            toast_error(l("Cannot open this report."));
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
        let Ok(id) = super::team::new_id("report") else {
            toast_error(l("Cannot open this report."));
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
            toast_error(l(
                "Unsupported formatting. Simplify the content before saving.",
            ));
            return;
        }
        let Ok(markdown) = writer.serialize(edit.doc()) else {
            toast_error(l("Cannot save this report."));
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
                        toast_error(l(
                            "Choose a UTF-8 CSV with unique headers and up to 16 columns.",
                        ));
                    }
                }
            })
        });
    }
}

pub(super) fn entry(nav: Nav) -> impl IntoElement {
    // A new document must carry a real thread id. The window can mount
    // before the first Personal Host snapshot has supplied one.
    when(
        move || {
            nav.store
                .read(|s| s.tray_ready && !s.active_thread_id.is_empty())
        },
        move || {
            icon_action("report-library", "files", l("Reports"), false, move || {
                nav.browser.set(false);
                nav.inspect.set(false);
                if nav.reports.visible() {
                    nav.reports.hide()
                } else {
                    nav.reports.library()
                }
            })
        },
    )
}
pub(super) fn message_chips(msg: Memo<Option<crate::store::MessageItem>>) -> impl IntoElement {
    let desk = use_context::<Desk>().expect("desktop report scope");
    when(
        move || desk.chips.with(|c| !c.is_empty()),
        move || dynamic(move || msg.with(|m| m.as_ref().and_then(|m| chip(m.key.as_str())))),
    )
}
fn chip(key: &str) -> Option<AnyElement> {
    let desk = use_context::<Desk>().expect("desktop report scope");
    desk.chips.with(|chips| {
        let rows = chips.get(key)?;
        let mut items = view().gap_1();
        for r in rows {
            let id = r.id.clone();
            items = items.child(
                button()
                    .test_id("report-chip")
                    .variant(ButtonVariant::Outline)
                    .child(icon().name("file-text").size(15.))
                    .child(text(r.draft.title.clone()).app_class("line-clamp-1"))
                    .child(caption_text(facts(r)))
                    .on_press(move |_: &()| desk.show(id.clone())),
            );
        }
        Some(items.into_element())
    })
}
fn facts(r: &Report) -> String {
    let n = r.draft.data.as_ref().map_or(0, |t| t.rows.len());
    let mut facts = format!("v{}", r.rev);
    if n > 0 {
        facts.push_str(&format!(" · {n} {}", l("rows")))
    }
    if !r.draft.as_of.is_empty() {
        facts.push_str(&format!(" · {}", r.draft.as_of))
    }
    facts
}
pub(super) fn create_button(
    current: impl Fn() -> Option<(String, SharedString)> + 'static,
) -> impl IntoElement {
    let desk = use_context::<Desk>().expect("desktop report scope");
    icon_action(
        "report-from-reply",
        "file-plus-2",
        l("Create report from reply"),
        false,
        move || {
            if let Some((key, text)) = current() {
                desk.create(Some(key), text.to_string())
            }
        },
    )
}
pub(super) fn panel(nav: Nav) -> impl IntoElement {
    let desk = nav.reports;
    view()
        .test_id("report-panel")
        .flex_1()
        .min_w(px(0.))
        .gap_2()
        .p_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(icon_action(
                    "reports-back",
                    "files",
                    l("Reports"),
                    false,
                    move || desk.library(),
                ))
                .child(view().flex_1().child(section_heading(l("Reports"), 2)))
                .child(icon_action(
                    "report-new",
                    "plus",
                    l("New report"),
                    move || nav.busy(),
                    move || desk.create(None, String::new()),
                ))
                .child(icon_action(
                    "report-close",
                    "x",
                    l("Close reports"),
                    false,
                    move || desk.hide(),
                )),
        )
        .child(dynamic(move || match desk.screen.get() {
            Some(Screen::Editor) => untracked(move || editor(nav)),
            Some(Screen::Reader(id)) => reader(nav, &id),
            _ => library(nav),
        }))
}
fn library(nav: Nav) -> AnyElement {
    let desk = nav.reports;
    let mut rows = view().gap_2();
    if desk.reopen.get() {
        rows = rows.child(action_button(
            "resume-draft",
            l("Resume draft"),
            ButtonVariant::Outline,
            ButtonSize::Sm,
            Some("pencil"),
            false,
            move || desk.resume(),
        ));
    }
    let Some(bot) = nav.active() else {
        return rows.into_element();
    };
    let library = nav.board.get().reports;
    let pinned = library.pins.get(&bot.id).cloned().unwrap_or_default();
    let mut items = library
        .items
        .into_iter()
        .rev()
        .filter(|r| r.bot == bot.id)
        .collect::<Vec<_>>();
    items.sort_by_key(|r| !pinned.contains(&r.id));
    if items.is_empty() {
        rows = rows.child(caption_text(l(
            "No reports yet. Create one here or from a reply.",
        )))
    }
    for r in items {
        let id = r.id.clone();
        rows = rows.child(
            button()
                .test_id("report-item")
                .variant(ButtonVariant::Outline)
                .h(px(64.))
                .py_2()
                .child(
                    icon()
                        .name(if pinned.contains(&r.id) {
                            "star"
                        } else {
                            "file-text"
                        })
                        .size(15.),
                )
                .child(
                    view()
                        .flex_1()
                        .gap_1()
                        .child(body_text(r.draft.title.clone()))
                        .child(caption_text(facts(&r))),
                )
                .on_press(move |_: &()| desk.show(id.clone())),
        );
    }
    scroll().flex_1().child(rows).into_element()
}
fn field(id: &'static str, label: &'static str, value: Signal<SharedString>) -> impl IntoElement {
    field_group_input(
        id,
        label,
        label,
        None,
        true,
        move || Some(value.get()),
        false,
        move |v: &SharedString| value.set(v.clone()),
    )
}
fn editor(nav: Nav) -> AnyElement {
    let desk = nav.reports;
    let Some(session) = desk.session.with(|v| v.clone()) else {
        return view().into_element();
    };
    let schema = session.state().schema().clone();
    let mut controls = view().flex_row().items_center().gap_1();
    for (id, art, label, cmd) in [
        (
            "report-bold",
            "bold",
            "Bold",
            toggle_mark(schema.mark_type("bold").unwrap(), None, true),
        ),
        (
            "report-italic",
            "italic",
            "Italic",
            toggle_mark(schema.mark_type("italic").unwrap(), None, true),
        ),
        ("report-undo", "undo-2", "Undo", command(history::undo)),
        ("report-redo", "redo-2", "Redo", command(history::redo)),
    ] {
        let editor = session.clone();
        controls = controls.child(icon_action(id, art, l(label), false, move || {
            editor.run(&cmd);
        }));
    }
    let saving = move || nav.busy() || desk.waiting.with(Option::is_some);
    let block = desk.block.get_untracked();
    let needs_title = desk.work.with(|r| {
        block
            .as_ref()
            .and_then(|id| r.as_ref()?.layout.as_ref()?.spec.element(id))
            .is_none_or(|e| e.kind != "narrative")
    });
    let mut form = view().test_id("report-editor").flex_1().gap_2();
    if needs_title {
        form = form.child(field(
            "report-title",
            l(if block.is_some() {
                "Block title"
            } else {
                "Report title"
            }),
            desk.title,
        ));
    }
    if block.is_none() {
        form = form.child(field("report-date", l("Data as of"), desk.date));
        controls = controls.child(view().flex_1()).child(action_button(
            "report-import",
            l("Import CSV"),
            ButtonVariant::Outline,
            ButtonSize::Sm,
            Some("grid-2x2"),
            false,
            move || desk.import(),
        ));
    }
    form.child(controls)
        .child(dynamic(move || {
            let Some(data) = desk.data.get() else {
                return view().into_element();
            };
            view()
                .flex_row()
                .items_center()
                .child(view().flex_1().child(caption_text(format!(
                    "{} · {} {}",
                    data.name,
                    data.rows.len(),
                    l("rows")
                ))))
                .child(icon_action(
                    "remove-csv",
                    "x",
                    l("Remove data"),
                    false,
                    move || desk.data.set(None),
                ))
                .into_element()
        }))
        .child(
            view()
                .flex_1()
                .border_1()
                .border_color(move || nsh_base::theme().border)
                .rounded_md()
                .p_2()
                .child(
                    rich_editor()
                        .test_id("report-body")
                        .editor(session)
                        .size_full(),
                ),
        )
        .child(
            view()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(action_button(
                    "report-discard",
                    l("Discard draft"),
                    ButtonVariant::Outline,
                    ButtonSize::Sm,
                    None,
                    saving,
                    move || {
                        desk.session.replace(None);
                        desk.work.replace(None);
                        desk.reopen.set(false);
                        desk.library()
                    },
                ))
                .child(action_button(
                    "report-save",
                    l("Save report"),
                    ButtonVariant::Default,
                    ButtonSize::Sm,
                    None,
                    move || saving() || needs_title && desk.title.get().trim().is_empty(),
                    move || desk.commit(),
                )),
        )
        .into_element()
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
            ai_interpretation: l("Summary").into(),
            no_value: l("No data").into(),
            ..Default::default()
        }))
        .actions_enabled(false)
}
fn reader(nav: Nav, id: &str) -> AnyElement {
    let desk = nav.reports;
    let library = nav.board.get().reports;
    let Some(report) = library.items.iter().find(|r| r.id == id).cloned() else {
        return caption_text(l("Cannot open this report.")).into_element();
    };
    let pinned = library
        .pins
        .get(&report.bot)
        .is_some_and(|ids| ids.contains(&report.id));
    let target = report.id.clone();
    let edit = report.clone();
    let mut panel = view().gap_2().flex_1();
    if report.layout.is_none() {
        panel = panel.child(section_heading(report.draft.title.clone(), 2));
    }
    panel = panel.child(caption_text(facts(&report))).child(
        view()
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap_1()
            .child(action_button(
                "report-pin",
                l(if pinned { "Unpin report" } else { "Pin report" }),
                if pinned {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Outline
                },
                ButtonSize::Sm,
                Some("star"),
                move || nav.busy(),
                move || {
                    desk.send(Change::Pin {
                        id: target.clone(),
                        pinned: !pinned,
                    })
                },
            ))
            .child(edit_menu(nav, edit))
            .child(export(desk, report.clone())),
    );
    if report.draft.data.is_none() && report.layout.as_ref().is_none_or(|s| s.simple()) {
        let choices = nav.board.with(|board| {
            library
                .plugin_tools
                .iter()
                .filter(|t| {
                    board
                        .automation
                        .tools
                        .get(&report.bot)
                        .and_then(|tools| tools.get(&t.server))
                        == Some(&t.url)
                })
                .cloned()
                .collect::<Vec<_>>()
        });
        if !choices.is_empty() {
            panel = panel.child(plugin_picker(nav, report.clone(), choices));
        }
    }
    if report.draft.data.is_some() && report.layout.is_none() {
        let id = report.id.clone();
        let base = report.rev;
        panel = panel.child(action_button(
            "report-dashboard",
            l("Tabbed dashboard"),
            ButtonVariant::Outline,
            ButtonSize::Sm,
            Some("grid-2x2"),
            move || nav.busy(),
            move || {
                desk.send(Change::Dashboard {
                    id: id.clone(),
                    base,
                })
            },
        ));
    }
    if report.draft.data.is_some()
        || report
            .layout
            .as_ref()
            .is_some_and(|s| !s.sources.is_empty())
    {
        panel = panel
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
                            .child(
                                tabs_trigger()
                                    .test_id("reader-report")
                                    .value("report")
                                    .child(text(l("Report"))),
                            )
                            .child(
                                tabs_trigger()
                                    .test_id("reader-data")
                                    .value("data")
                                    .child(text(l("Data"))),
                            ),
                    ),
            )
            .child(
                nsh_design::input()
                    .test_id("report-filter")
                    .placeholder(l("Filter data"))
                    .value(move || Some(desk.query.get()))
                    .on_change(move |s: &SharedString| desk.query.set(s.clone())),
            );
    }
    let page = linked_signal(move || {
        let _ = desk.query.get();
        let _ = desk.table.get();
        0usize
    });
    panel
        .child(scroll().flex_1().child(dynamic(move || {
            let q = desk.query.get();
            if report.layout.is_some() && !desk.tab.get() {
                return view().gap_2().child(dashboard(desk, report.clone(), &q));
            }
            let filtered = filtered(desk, &report, q.as_ref());
            let count = filtered.draft.data.as_ref().map_or(0, |d| d.rows.len());
            const PAGE: usize = 50;
            let pages = count.div_ceil(PAGE);
            let at = page.get().min(pages.saturating_sub(1));
            let mut slice = filtered;
            if pages > 1
                && let Some(d) = Arc::make_mut(&mut slice).draft.data.as_mut()
            {
                d.rows = d
                    .rows
                    .drain(at * PAGE..((at + 1) * PAGE).min(count))
                    .collect();
            }
            let mut rows = view().gap_2();
            if desk.tab.get() {
                rows = rows.child(sources(nav, &report));
            }
            if !desk.tab.get() || slice.draft.data.is_some() {
                rows = rows.child(content(&slice, desk.tab.get()));
            }
            if pages > 1 {
                rows = rows.child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(icon_action(
                            "report-prev",
                            "chevron-left",
                            l("Previous page"),
                            at == 0,
                            move || page.set(at.saturating_sub(1)),
                        ))
                        .child(caption_text(format!("{} / {pages}", at + 1)))
                        .child(icon_action(
                            "report-next",
                            "chevron-right",
                            l("Next page"),
                            at + 1 >= pages,
                            move || page.set(at + 1),
                        )),
                );
            } else if count == 0 && slice.draft.data.is_some() {
                rows = rows.child(caption_text(l("No data")));
            }
            rows
        })))
        .into_element()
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
fn export(desk: Desk, r: Arc<Report>) -> impl IntoElement {
    dynamic(move || {
        let data = desk.tab.get();
        let mut menu = dropdown_menu().trigger(
            button()
                .test_id("report-export")
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Sm)
                .child(l("Export"))
                .child(icon().name("chevron-down").size(14.)),
        );
        let report = r.clone();
        menu = menu.child(
            dropdown_menu_item()
                .label(if data { "CSV" } else { "Markdown" })
                .on_select(move |_: &()| {
                    local(
                        filtered(desk, &report, &desk.query.get_untracked()),
                        if data { "csv" } else { "md" },
                    )
                }),
        );
        if !data {
            for (label, ext) in [("PDF", "pdf"), ("HTML", "html")] {
                let report = r.clone();
                menu = menu.child(dropdown_menu_item().label(label).on_select(move |_: &()| {
                    local(filtered(desk, &report, &desk.query.get_untracked()), ext)
                }));
            }
        }
        let choices = desk.store.read(|s| s.connections.clone());
        for (p, state) in choices {
            if !matches!(state, State::Connected { .. })
                || !p.documents()
                || data && !matches!(p, Provider::Google | Provider::OneDrive)
            {
                continue;
            }
            let report = r.clone();
            menu = menu.child(
                dropdown_menu_item()
                    .label(l(p.title()))
                    .on_select(move |_: &()| {
                        super::connections::save_report(
                            p,
                            filtered(desk, &report, &desk.query.get_untracked()),
                            if data { Format::Csv } else { Format::Report },
                        )
                    }),
            );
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
                    "pdf" => super::browser::host::print_report(&r.draft.html())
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
                toast_info(l("Report exported"));
            } else {
                toast_error(l("Export failed. Check the file and browser."));
            }
        })
    });
}

use crate::board::reports::surface::Surface;
fn selection(desk: Desk, r: &Report, s: &Surface) -> gen_ui_core::visibility::FilterSelection {
    let id = desk.reader.with(|h| h.id());
    s.reader_selection(&id, &r.bot, &r.id)
}
fn edit_menu(nav: Nav, r: Arc<Report>) -> AnyElement {
    let desk = nav.reports;
    let Some(s) = &r.layout else {
        return action_button(
            "report-edit",
            l("Edit"),
            ButtonVariant::Outline,
            ButtonSize::Sm,
            Some("pencil"),
            move || nav.busy(),
            move || desk.edit((*r).clone()),
        )
        .into_element();
    };
    let mut menu = dropdown_menu().trigger(
        button()
            .test_id("report-edit")
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Outline)
            .child(l("Edit block"))
            .child(icon().name("chevron-down").size(14.)),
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
            ai_interpretation: l("Summary").into(),
            no_value: l("No data").into(),
            block_failed: l("Source unavailable").into(),
            block_degraded: l("Retry limit reached").into(),
            retry: l("Retry").into(),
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
fn sources(nav: Nav, r: &Report) -> impl IntoElement + use<> {
    let desk = nav.reports;
    let mut rows = view().gap_1();
    let add = |element: String, d: &Data, attempts: u8, failed: bool, selected: bool| {
        let mut line = view().flex_row().flex_wrap().gap_1().items_center();
        if r.layout.is_some() {
            let choice = element.clone();
            line = line.child(
                button()
                    .size(ButtonSize::Sm)
                    .variant(if selected {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Outline
                    })
                    .child(d.caption())
                    .on_press(move || desk.table.set(choice.clone())),
            );
        }
        if d.refreshable() {
            let id = r.id.clone();
            let base = r.rev;
            if attempts > 0 {
                line = line.child(caption_text(format!("{attempts} / 4")));
            }
            if failed {
                line = line.child(caption_text(l("Source unavailable")));
            }
            line = line.child(
                button()
                    .test_id(&format!("report-refresh-{element}"))
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::Outline)
                    .disabled(move || nav.busy() || attempts >= 4)
                    .child(l(if attempts >= 4 {
                        "Retry limit reached"
                    } else if failed {
                        "Retry"
                    } else if d.plugin_target().is_some() {
                        "Replay request"
                    } else {
                        "Refresh data"
                    }))
                    .on_press(move || {
                        desk.send(Change::Refresh {
                            id: id.clone(),
                            base,
                            element: element.clone(),
                        })
                    }),
            );
        }
        line
    };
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
                chosen == e.id || chosen.is_empty() && first && !failed,
            ));
            if !failed {
                first = false
            }
        }
    } else if let Some(d) = r.draft.data.as_ref() {
        rows = rows.child(add("table".into(), d, 0, false, true));
    }
    rows
}

fn plugin_picker(
    nav: Nav,
    report: Arc<Report>,
    choices: Vec<crate::board::reports::plugin::Target>,
) -> impl IntoElement {
    use crate::board::reports::plugin::{Request, Target};
    let selected = signal(None::<Target>);
    let input = signal(SharedString::from("{}"));
    let pointer = signal(SharedString::default());
    let mut menu = dropdown_menu().trigger(
        button()
            .test_id("report-add-source")
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .child(l("Plugin data"))
            .child(icon().name("chevron-down").size(14.)),
    );
    for target in choices {
        menu = menu.child(
            dropdown_menu_item()
                .label(format!(
                    "{} · {} · {}",
                    target.plugin, target.server, target.tool
                ))
                .on_select(move |_: &()| {
                    input.set("{}".into());
                    pointer.set(SharedString::default());
                    selected.set(Some(target.clone()));
                }),
        );
    }
    view().gap_1().child(menu).child(dynamic(move || {
        let Some(target) = selected.get() else {
            return view().into_element();
        };
        let doc = report.clone();
        view()
            .gap_1()
            .child(caption_text(format!(
                "{} · {} · {}",
                target.plugin, target.server, target.tool
            )))
            .child(caption_text(target.url.clone()))
            .child(field_group_textarea(
                "report-plugin-arguments",
                l("Arguments (JSON object)"),
                "{}",
                move || Some(input.get()),
                move || nav.busy(),
                move |v: &SharedString| input.set(v.clone()),
            ))
            .child(field(
                "report-plugin-pointer",
                l("JSON pointer (optional)"),
                pointer,
            ))
            .child(caption_text(l(
                "The request is saved with this report. Keep credentials in the connector.",
            )))
            .child(
                view()
                    .flex_row()
                    .gap_1()
                    .child(action_button(
                        "report-source-cancel",
                        l("Cancel"),
                        ButtonVariant::Ghost,
                        ButtonSize::Sm,
                        None,
                        move || nav.busy(),
                        move || selected.set(None),
                    ))
                    .child(action_button(
                        "report-source-run",
                        l("Run and attach"),
                        ButtonVariant::Default,
                        ButtonSize::Sm,
                        None,
                        move || nav.busy(),
                        move || {
                            let Ok(input) = serde_json::from_str(&input.get_untracked()) else {
                                toast_error(l("Use a JSON object for arguments."));
                                return;
                            };
                            let ptr = pointer.get_untracked();
                            let request = Request {
                                target: target.clone(),
                                input,
                                pointer: (!ptr.is_empty()).then(|| ptr.to_string()),
                            };
                            if let Err(err) = request.validate() {
                                toast_error(err.to_string());
                                return;
                            }
                            nav.reports.send(Change::AttachPlugin {
                                id: doc.id.clone(),
                                base: doc.rev,
                                request,
                            })
                        },
                    )),
            )
            .into_element()
    }))
}
