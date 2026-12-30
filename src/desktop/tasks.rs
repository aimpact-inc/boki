//! The desktop task board. Only the owning window may submit a command. A conversation
//! contributes a draft; choosing its project and saving it are separate user actions.

use std::time::Duration;

use nsh_core::prelude::*;
use nsh_design::{ButtonVariant, spinner, toast_error, toast_info};
use tokio::sync::oneshot;

use super::nav::{Nav, new_id, sidebar_btn};
use crate::code::CodeStore;
use crate::managed::{Action, Phase, Report};
use crate::store::{BokiStore, DesktopTab};
use crate::tasks::{
    Answer, Brief, Project, Source, Task, TaskAction, TaskChange, TaskCommand, TaskQuery,
    TaskState, TaskView,
};
use crate::trf;
use crate::ui::{
    Pick, bar, bar_title, btn, caption, column, confirm, folder_input, form_field, heading,
    icon_btn, label, mono, notice, panel, pick_btn, primary_btn, quiet_btn, row, row_text, rows,
    say, section, text_area, text_input, toggle_named, tr,
};

const PAGE: usize = 30;

#[derive(Clone, PartialEq, Eq)]
enum Screen {
    Board,
    Project,
    Write,
    Detail(Box<Task>),
}

#[derive(Clone, Copy)]
struct Draft {
    edit: Signal<Option<Task>>,
    source: Signal<Option<Source>>,
    title: Signal<SharedString>,
    goal: Signal<SharedString>,
    criteria: Signal<SharedString>,
    delivery: Signal<SharedString>,
    project: Signal<Option<String>>,
}

#[derive(Clone, Copy)]
struct Registration {
    change: Signal<Option<Project>>,
    folder: Signal<SharedString>,
    remote: Signal<SharedString>,
    target: Signal<SharedString>,
    preview: Signal<Option<Project>>,
    resume: Signal<bool>,
}

#[derive(Clone, Copy)]
pub struct Desk {
    pub open: Signal<bool>,
    store: BokiStore,
    owner: Owner,
    screen: Signal<Screen>,
    filter: Signal<Option<String>>,
    board: Signal<Option<TaskView>>,
    draft: Draft,
    register: Registration,
    pending: Signal<bool>,
    failure: Signal<Option<SharedString>>,
    run: Signal<Option<Report>>,
    active: Signal<Option<(String, u64, u64)>>,
    inspected: Signal<bool>,
    generation: Stored<u64>,
}

fn field() -> Signal<SharedString> {
    signal(SharedString::default())
}

fn optional(field: Signal<SharedString>) -> Option<String> {
    let text = field.get_untracked().trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn task_error(error: crate::tasks::TaskError) -> SharedString {
    match error {
        crate::tasks::TaskError::Dependency(e) => tr(e.key()),
        other => say(&other.to_string()),
    }
}

async fn ask<T>(send: impl FnOnce(Answer<T>)) -> Result<T, SharedString> {
    let (tx, rx) = oneshot::channel();
    send(tx);
    rx.await
        .map_err(|_| tr("code.hostGone"))?
        .map_err(task_error)
}

impl Desk {
    pub fn install(store: BokiStore) -> Self {
        Self {
            open: signal(false),
            store,
            owner: Owner::current(),
            screen: signal(Screen::Board),
            filter: signal(None),
            board: signal(None),
            draft: Draft {
                edit: signal(None),
                source: signal(None),
                title: field(),
                goal: field(),
                criteria: field(),
                delivery: field(),
                project: signal(None),
            },
            register: Registration {
                change: signal(None),
                folder: field(),
                remote: field(),
                target: field(),
                preview: signal(None),
                resume: signal(false),
            },
            pending: signal(false),
            failure: signal(None),
            run: signal(None),
            active: signal(None),
            inspected: signal(false),
            generation: stored(0),
        }
    }

    pub fn show(self, code: CodeStore) {
        code.to_inbox();
        self.open.set(true);
        self.store.set_desktop_tab(DesktopTab::Code);
        if untracked(|| super::code::tasks_ready(code))
            && self.screen.get_untracked() == Screen::Board
        {
            self.load(false);
        }
    }

    /// The board shows, perhaps opened before tasks could be read.
    pub(super) fn arrive(self) {
        spawn(async move {
            let failed = self.failure.with_untracked(Option::is_some)
                && self.screen.get_untracked() == Screen::Board;
            if failed || self.board.with_untracked(Option::is_none) {
                self.load(false);
            }
        });
    }

    pub fn compose(self, code: CodeStore, title: String, goal: String, source: Option<Source>) {
        if !untracked(|| super::code::tasks_ready(code)) || self.pending.get_untracked() {
            return;
        }
        if matches!(self.screen.get_untracked(), Screen::Project | Screen::Write) {
            self.show(code);
            toast_info(tr("code.draftFirst"));
            return;
        }
        self.write(None, title, goal, source);
        self.show(code);
        self.load(false);
    }

    fn write(self, edit: Option<Task>, title: String, goal: String, source: Option<Source>) {
        let d = self.draft;
        d.title.set(title.into());
        d.goal.set(goal.into());
        d.criteria.set(
            edit.as_ref()
                .map(|t| t.brief.criteria.join("\n"))
                .unwrap_or_default()
                .into(),
        );
        d.delivery.set(
            edit.as_ref()
                .and_then(|t| t.brief.delivery.clone())
                .unwrap_or_default()
                .into(),
        );
        d.project
            .set(edit.as_ref().map(|t| t.project.clone()).or_else(|| {
                if source.is_none() && d.title.get_untracked().is_empty() {
                    self.filter.get_untracked()
                } else {
                    None
                }
            }));
        d.edit.set(edit);
        d.source.set(source);
        self.go(Screen::Write);
    }

    fn registration(self, project: Option<Project>) {
        let r = self.register;
        r.resume.set(self.screen.get_untracked() == Screen::Write);
        r.folder.set(
            project
                .as_ref()
                .map(|p| p.root.clone())
                .unwrap_or_default()
                .into(),
        );
        r.remote.set(
            project
                .as_ref()
                .and_then(|p| p.binding.as_ref())
                .map(|b| b.remote.clone())
                .unwrap_or_default()
                .into(),
        );
        r.target.set(
            project
                .as_ref()
                .and_then(|p| p.target.clone())
                .unwrap_or_default()
                .into(),
        );
        r.preview.set(None);
        r.change.set(project);
        self.go(Screen::Project);
    }

    fn go(self, screen: Screen) {
        self.generation.replace(self.generation.get() + 1);
        self.failure.set(None);
        self.inspected.set(false);
        self.run.set(None);
        self.screen.set(screen);
    }

    fn load(self, more: bool) {
        if self.pending.get_untracked() {
            return;
        }
        let after = if more {
            self.board
                .with_untracked(|v| v.as_ref().and_then(|v| v.next.clone()))
        } else {
            None
        };
        let query = TaskQuery {
            project: self.filter.get_untracked(),
            after,
            limit: PAGE,
            ..Default::default()
        };
        self.pending.set(true);
        self.failure.set(None);
        self.owner.run(|| {
            spawn(async move {
                let result = ask(|answer| self.store.tasks(query, answer)).await;
                self.pending.set(false);
                match result {
                    Ok(mut view) => {
                        if more && let Some(mut old) = self.board.get_untracked() {
                            old.tasks.append(&mut view.tasks);
                            view.tasks = old.tasks;
                            old.phases.append(&mut view.phases);
                            view.phases = old.phases;
                        }
                        self.active.set(view.active.clone());
                        self.board.set(Some(view));
                    }
                    Err(error) => self.failure.set(Some(error)),
                }
            })
        });
    }

    fn select(self, project: Option<String>) {
        if self.pending.get_untracked() {
            return;
        }
        self.filter.set(project);
        self.board.set(None);
        self.load(false);
    }

    fn submit(self, action: TaskAction) {
        if self.pending.get_untracked() {
            return;
        }
        let Ok(request) = new_id("task") else {
            toast_error(tr("code.hostGone"));
            return;
        };
        let registration = matches!(
            action,
            TaskAction::Confirm { .. } | TaskAction::Rebind { .. }
        );
        self.pending.set(true);
        self.owner.run(|| {
            spawn(async move {
                let command = TaskCommand { request, action };
                let result = ask(|answer| self.store.task_command(command, answer)).await;
                self.pending.set(false);
                match result {
                    Ok(receipt) => {
                        if registration && self.register.resume.get_untracked() {
                            self.draft.project.set(Some(receipt.id));
                            self.go(Screen::Write);
                        } else {
                            if registration {
                                self.filter.set(Some(receipt.id));
                            } else if self.screen.get_untracked() == Screen::Write {
                                self.filter.set(self.draft.project.get_untracked());
                                if !receipt.created && self.draft.edit.get_untracked().is_none() {
                                    toast_info(tr("code.exists"));
                                }
                            }
                            self.go(Screen::Board);
                        }
                        self.load(false);
                    }
                    Err(error) => self.failure.set(Some(error)),
                }
            })
        });
    }

    fn change(self, task: &Task, change: TaskChange) {
        self.submit(TaskAction::Change {
            task: task.id.clone(),
            revision: task.revision,
            change,
        });
    }

    fn preview(self) {
        if self.pending.get_untracked() {
            return;
        }
        let r = self.register;
        let values = move || {
            (
                r.folder.get_untracked().trim().to_owned(),
                optional(r.remote),
                optional(r.target),
            )
        };
        let original = values();
        let (folder, remote, target) = original.clone();
        self.pending.set(true);
        self.failure.set(None);
        self.owner.run(|| {
            spawn(async move {
                let result =
                    ask(|answer| self.store.preview_project(folder, remote, target, answer)).await;
                self.pending.set(false);
                if original != values() {
                    return;
                }
                match result {
                    Ok(project) => r.preview.set(Some(project)),
                    Err(error) => self.failure.set(Some(error)),
                }
            })
        });
    }

    fn running(self) -> bool {
        self.run
            .with(|r| r.as_ref().is_some_and(|r| is_active(r.phase)))
    }

    fn manage(self, task: Task, action: Action) {
        self.run_action(task.id, task.revision, action);
    }

    fn run_action(self, id: String, revision: u64, action: Action) {
        if self.pending.get_untracked() {
            return;
        }
        let stopping = matches!(action, Action::Stop(_));
        let generation = self.generation.get() + 1;
        self.generation.replace(generation);
        self.failure.set(None);
        self.pending.set(action != Action::Inspect);
        self.owner.run(|| {
            spawn(async move {
                let mut next = action;
                loop {
                    let result =
                        ask(|answer| self.store.manage(id.clone(), revision, next, answer)).await;
                    if self.generation.get() != generation {
                        return;
                    }
                    self.pending.set(false);
                    let (active, is_stopping) = match result {
                        Ok(report) => {
                            let active = report.as_ref().is_some_and(|r| is_active(r.phase));
                            let is_stopping =
                                report.as_ref().is_some_and(|r| r.phase == Phase::Stopping);
                            if let Some(r) = report.as_ref().filter(|_| active) {
                                self.active.set(Some((id.clone(), revision, r.generation)));
                            } else if self.active.with_untracked(|current| {
                                current.as_ref().is_some_and(|(at, _, _)| *at == id)
                            }) {
                                self.active.set(None);
                            }
                            let current = self.screen.with_untracked(
                                |page| matches!(page, Screen::Detail(task) if task.id == id),
                            );
                            if current {
                                self.run.set(report);
                                self.inspected.set(true);
                            } else if !stopping {
                                return;
                            }
                            (active, is_stopping)
                        }
                        Err(error) => {
                            self.failure.set(Some(error));
                            return;
                        }
                    };
                    if !active {
                        return;
                    }
                    let delay = if is_stopping {
                        Duration::from_millis(250)
                    } else {
                        Duration::from_secs(2)
                    };
                    tokio::time::sleep(delay).await;
                    if self.generation.get() != generation {
                        return;
                    }
                    next = Action::Inspect;
                }
            })
        });
    }

    pub fn waiting(self) -> usize {
        self.store.read(|s| {
            s.pending_approvals
                .keys()
                .filter(|id| crate::managed::owns(id))
                .count()
        })
    }

    fn pending_approval(self) -> Option<(SharedString, crate::store::PendingApproval)> {
        self.store.read(|s| {
            s.pending_approvals
                .iter()
                .find(|(id, _)| crate::managed::owns(id))
                .map(|(id, ask)| (id.clone(), ask.clone()))
        })
    }

    fn active_project_root(self) -> Option<String> {
        let (task_id, _, _) = self.active.get()?;
        self.board.with(|board| {
            let board = board.as_ref()?;
            let task = board.tasks.iter().find(|t| t.id == task_id)?;
            board
                .projects
                .iter()
                .find(|p| p.id == task.project)
                .map(|p| p.root.clone())
        })
    }

    pub(super) fn waiting_in_filter(self, project: Option<String>) -> bool {
        self.waiting() > 0
            && match (project, self.active_project_root()) {
                (Some(only), Some(root)) => only == root,
                _ => true,
            }
    }

    pub(super) fn waiting_elsewhere(self, project: Option<String>) -> usize {
        if self.waiting() > 0 && !self.waiting_in_filter(project) {
            self.waiting()
        } else {
            0
        }
    }

    pub(super) fn sync_waiting(self, code: CodeStore) {
        if self.waiting() == 0
            || self.pending.get_untracked()
            || !untracked(|| super::code::tasks_ready(code))
        {
            return;
        }
        if self.board.with_untracked(Option::is_none) {
            self.load(false);
        }
        if self.active.with_untracked(Option::is_none) {
            let generation = self.generation.get();
            self.owner.run(|| {
                spawn(async move {
                    let Ok(active) = ask(|answer| self.store.active_code_task(answer)).await else {
                        return;
                    };
                    if generation == self.generation.get()
                        && self.active.with_untracked(Option::is_none)
                    {
                        self.active.set(active);
                    }
                })
            });
        }
    }

    pub fn open_waiting(self, code: CodeStore) {
        code.to_inbox();
        self.open.set(true);
        self.store.set_desktop_tab(DesktopTab::Code);
        let existing = self.active.get_untracked().and_then(|(id, _, _)| {
            self.board
                .with_untracked(|b| b.as_ref()?.tasks.iter().find(|t| t.id == id).cloned())
        });
        if let Some(task) = existing {
            self.go(Screen::Detail(Box::new(task.clone())));
            self.manage(task, Action::Inspect);
            return;
        }
        if self.pending.get_untracked() {
            return;
        }
        let generation = self.generation.get() + 1;
        self.generation.replace(generation);
        self.pending.set(true);
        self.failure.set(None);
        self.owner.run(|| {
            spawn(async move {
                let active = ask(|answer| self.store.active_code_task(answer)).await;
                let board = ask(|answer| {
                    self.store.tasks(
                        TaskQuery {
                            limit: PAGE,
                            ..Default::default()
                        },
                        answer,
                    )
                })
                .await;
                if self.generation.get() != generation {
                    return;
                }
                self.pending.set(false);
                if let Ok(active) = active {
                    self.active.set(active);
                }
                match board {
                    Ok(view) => {
                        let target = self
                            .active
                            .get_untracked()
                            .or_else(|| view.active.clone())
                            .and_then(|(id, _, _)| view.tasks.iter().find(|t| t.id == id).cloned());
                        if view.active.is_some() {
                            self.active.set(view.active.clone());
                        }
                        self.board.set(Some(view));
                        if let Some(task) = target {
                            self.go(Screen::Detail(Box::new(task.clone())));
                            self.manage(task, Action::Inspect);
                        } else {
                            self.go(Screen::Board);
                        }
                    }
                    Err(error) => self.failure.set(Some(error)),
                }
            })
        });
    }

    pub(super) fn inbox_row(self, code: CodeStore) -> impl IntoElement {
        when(
            move || super::code::tasks_ready(code) && self.waiting_in_filter(code.project()),
            move || {
                let title = computed(move || {
                    let active = self.active.get();
                    self.board
                        .with(|b| {
                            let (id, _, _) = active.as_ref()?;
                            Some(
                                b.as_ref()?
                                    .tasks
                                    .iter()
                                    .find(|t| t.id == *id)?
                                    .brief
                                    .title
                                    .clone()
                                    .into(),
                            )
                        })
                        .unwrap_or_else(|| tr("code.task"))
                });
                let detail = computed(move || {
                    let mut parts = vec![tr("status.needsYou").to_string()];
                    if let Some((_, ask)) = self.pending_approval()
                        && !ask.target.is_empty()
                    {
                        parts.push(say(&ask.target).to_string());
                    }
                    if let Some(root) = self.active_project_root() {
                        parts.push(code.read(|s| s.project_name(&root)));
                    }
                    SharedString::from(parts.join(" · "))
                });
                let line = crate::ui::Line {
                    title,
                    detail,
                    look: computed(|| crate::ui::thread_look(crate::store::ThreadStatus::NeedsYou)),
                    unread: computed(|| false),
                    selected: computed(|| false),
                };
                crate::ui::line_row(
                    "code-task-inbox-row",
                    line,
                    false,
                    crate::ui::icon_tile("square-kanban"),
                    view(),
                    move || self.open_waiting(code),
                )
            },
        )
    }

    /// Recovery belongs to the unavailable page. Do not load the board or replace a
    /// newer attempt that reached this window while the Host was answering.
    pub(super) fn recover_active(self, code: CodeStore) {
        let generation = self.generation.get();
        let previous = self.active.get_untracked();
        spawn(async move {
            let Ok(active) = ask(|answer| self.store.active_code_task(answer)).await else {
                return;
            };
            if generation == self.generation.get()
                && previous == self.active.get_untracked()
                && !untracked(|| super::code::tasks_ready(code))
            {
                self.active.set(active);
            }
        });
    }

    /// Capture the displayed attempt in the button. A later attempt must never receive
    /// a click that was meant for this one.
    pub fn safe_stop(self) -> impl IntoElement {
        dynamic(move || {
            let Some((id, revision, attempt)) = self.active.get() else {
                return view().into_element();
            };
            quiet_btn(
                "task-stop",
                move || tr("code.stopActive"),
                self.pending,
                move || self.run_action(id.clone(), revision, Action::Stop(attempt)),
            )
            .into_element()
        })
    }
}

pub fn page(nav: Nav) -> impl IntoElement {
    let d = nav.tasks;
    view()
        .test_id("task-board")
        .flex_1()
        .child(
            bar()
                .child(sidebar_btn(nav))
                .child(when(
                    move || d.screen.get() != Screen::Board,
                    move || {
                        icon_btn(
                            "board-back",
                            "arrow-left",
                            "action.back",
                            d.pending,
                            move || {
                                if d.screen.get_untracked() == Screen::Project
                                    && d.register.resume.get_untracked()
                                {
                                    d.go(Screen::Write)
                                } else {
                                    d.go(Screen::Board);
                                    d.load(false);
                                }
                            },
                        )
                    },
                ))
                .child(bar_title(move || {
                    tr(match d.screen.get() {
                        Screen::Board => "code.board",
                        Screen::Project => "code.repository",
                        Screen::Write if d.draft.edit.with(Option::is_some) => "code.editTask",
                        Screen::Write => "code.newTask",
                        Screen::Detail(_) => "code.task",
                    })
                }))
                .child(when(
                    move || d.screen.get() == Screen::Board,
                    move || {
                        quiet_btn(
                            "board-refresh",
                            move || tr("code.refresh"),
                            d.pending,
                            move || d.load(false),
                        )
                    },
                )),
        )
        .child(when(move || d.pending.get(), spinner))
        .child(when(
            move || d.failure.with(Option::is_some),
            move || {
                notice(
                    "task-error",
                    "circle-alert",
                    true,
                    move || d.failure.get().unwrap_or_default(),
                    view(),
                )
            },
        ))
        .child(dynamic(move || {
            let screen = d.screen.get();
            untracked(move || {
                let content = match screen {
                    Screen::Board => list(d).into_element(),
                    Screen::Project => registration(d).into_element(),
                    Screen::Write => draft(d).into_element(),
                    Screen::Detail(task) => detail(d, *task).into_element(),
                };
                scroll()
                    .test_id("task-scroll")
                    .app_class("flex-1")
                    .child(column("gap-5 py-5").child(content))
            })
        }))
}

fn project_name(p: &Project) -> SharedString {
    match &p.binding {
        Some(b) => format!("{} · {}", b.full_name, p.root).into(),
        None => format!("{} · {}", p.root, tr("code.unbound")).into(),
    }
}

fn projects(d: Desk, filter: bool) -> impl IntoElement {
    dynamic(move || {
        let selected = if filter {
            d.filter.get()
        } else {
            d.draft.project.get()
        };
        let mut label = if filter {
            tr("code.all")
        } else {
            tr("code.pickProject")
        };
        let mut picks = vec![];
        if filter {
            picks.push(Pick::choice(
                tr("code.all"),
                selected.is_none(),
                move || d.select(None),
            ));
        }
        if let Some(board) = d.board.get() {
            for p in board.projects {
                let checked = selected.as_ref() == Some(&p.id);
                let name = project_name(&p);
                if checked {
                    label = name.clone();
                }
                picks.push(
                    Pick::choice(name, checked, move || {
                        if filter {
                            d.select(Some(p.id.clone()))
                        } else {
                            d.draft.project.set(Some(p.id.clone()));
                        }
                    })
                    .disabled(!filter && p.binding.is_none()),
                );
            }
        }
        pick_btn("board-project", false, label, picks)
    })
}

fn controls() -> View {
    view().app_class("flex-row flex-wrap items-center gap-2")
}

fn more(d: Desk) -> impl IntoElement {
    when(
        move || {
            d.board
                .with(|b| b.as_ref().is_some_and(|v| v.next.is_some()))
        },
        move || {
            quiet_btn(
                "board-more",
                move || tr("code.loadMore"),
                d.pending,
                move || d.load(true),
            )
        },
    )
}

fn list(d: Desk) -> impl IntoElement {
    view()
        .app_class("gap-4")
        .child(
            controls()
                .child(projects(d, true))
                .child(quiet_btn(
                    "project-add",
                    move || tr("code.addProject"),
                    d.pending,
                    move || d.registration(None),
                ))
                .child(primary_btn(
                    "task-new",
                    move || tr("code.newTask"),
                    d.pending,
                    move || d.write(None, String::new(), String::new(), None),
                )),
        )
        .child(dynamic(move || {
            let Some(board) = d.board.get() else {
                return view().into_element();
            };
            let mut list = view().app_class("gap-4");
            if !board.newer_projects.is_empty() || !board.newer_tasks.is_empty() {
                list = list.child(notice(
                    "board-update",
                    "circle-alert",
                    true,
                    move || tr("code.updateNeeded"),
                    view(),
                ));
            }
            let filter = d.filter.get();
            for p in &board.projects {
                if filter.as_ref() == Some(&p.id) || (filter.is_none() && p.binding.is_none()) {
                    let project = p.clone();
                    list = list.child(
                        rows().child(
                            row()
                                .child(row_text(
                                    project_name(p),
                                    p.target.clone().unwrap_or_default(),
                                ))
                                .child(quiet_btn(
                                    "project-change",
                                    move || tr("code.rebind"),
                                    d.pending,
                                    move || d.registration(Some(project.clone())),
                                )),
                        ),
                    );
                }
            }
            if board.projects.is_empty() {
                return list
                    .child(caption(move || tr("code.firstProject")))
                    .into_element();
            }
            if board.tasks.is_empty() {
                return list
                    .child(caption(move || tr("code.firstTask")))
                    .into_element();
            }
            let counts = board.totals;
            list = list.child(caption(move || {
                trf!(
                    "code.totals",
                    todo = counts.todo,
                    working = counts.working,
                    review = counts.review,
                    paused = counts.paused,
                    cancelled = counts.cancelled
                )
            }));
            let waiting_task = (d.waiting() > 0)
                .then(|| d.active.get().map(|(id, _, _)| id))
                .flatten();
            for word in [
                "status.working",
                "code.review",
                "code.todo",
                "code.paused",
                "code.cancelled",
            ] {
                let items = board
                    .tasks
                    .iter()
                    .filter(|t| section_of(t, board.phases.get(&t.id).copied()) == word)
                    .map(|task| {
                        let t = task.clone();
                        let project = board
                            .projects
                            .iter()
                            .find(|p| p.id == t.project)
                            .map_or_else(|| tr("code.unbound"), project_name);
                        let detail = if let Some(state) = board.phases.get(&t.id) {
                            let status = if *state == Phase::Running
                                && waiting_task.as_deref() == Some(t.id.as_str())
                            {
                                "status.needsYou"
                            } else {
                                phase(*state)
                            };
                            format!("{} · {}", tr(status), project).into()
                        } else if t.pause_reason.is_empty() {
                            project
                        } else {
                            format!("{} · {}", project, t.pause_reason).into()
                        };
                        row()
                            .child(row_text(t.brief.title.clone(), detail))
                            .child(quiet_btn(
                                "task-open",
                                move || tr("action.open"),
                                d.pending,
                                move || {
                                    d.go(Screen::Detail(Box::new(t.clone())));
                                    d.manage(t.clone(), Action::Inspect)
                                },
                            ))
                    })
                    .collect::<Vec<_>>();
                if !items.is_empty() {
                    list = list.child(section(word, rows().children(items)));
                }
            }
            list.into_element()
        }))
        .child(more(d))
}

fn registration(d: Desk) -> impl IntoElement {
    let r = d.register;
    effect(move || {
        let _ = (r.folder.get(), r.target.get(), r.remote.get());
        r.preview.set(None);
    });
    panel("project-registration")
        .child(form_field(
            "code.folder",
            folder_input("project-folder", "project-choose", "code.folder", r.folder),
        ))
        .child(form_field(
            "code.remote",
            text_input(
                "project-remote",
                "code.remote",
                "code.remoteHint",
                true,
                r.remote,
            ),
        ))
        .child(form_field(
            "code.target",
            text_input(
                "project-target",
                "code.target",
                "code.targetHint",
                true,
                r.target,
            ),
        ))
        .child(quiet_btn(
            "project-verify",
            move || tr("code.verify"),
            move || d.pending.get() || r.folder.with(|f| f.trim().is_empty()),
            move || d.preview(),
        ))
        .child(dynamic(move || {
            let Some(p) = r.preview.get() else {
                return view().into_element();
            };
            let Some(b) = &p.binding else {
                return caption(move || tr("code.unbound")).into_element();
            };
            let identity = format!("{}/{} · #{}", b.host, b.full_name, b.repository_id);
            let reference = format!(
                "{} · {} · {}",
                b.remote,
                p.target.as_deref().unwrap_or_default(),
                b.base_sha
            );
            rows()
                .child(
                    row().child(
                        view()
                            .app_class("gap-2 flex-1")
                            .child(heading(identity))
                            .child(mono(p.root.clone()))
                            .child(mono(reference)),
                    ),
                )
                .child(row().child(primary_btn(
                    "project-confirm",
                    move || tr("code.confirm"),
                    d.pending,
                    move || {
                        if r.preview.get_untracked().as_ref() != Some(&p) {
                            return;
                        }
                        d.submit(match r.change.get_untracked() {
                            None => TaskAction::Confirm { project: p.clone() },
                            Some(old) => TaskAction::Rebind {
                                project: old.id,
                                revision: old.revision,
                                confirmed: p.clone(),
                            },
                        })
                    },
                )))
                .into_element()
        }))
}

fn draft(d: Desk) -> impl IntoElement {
    let fields = d.draft;
    let edit = fields.edit.get_untracked();
    let body = panel("task-draft");
    let body = if edit.is_some() {
        body
    } else {
        body.child(form_field(
            "code.repository",
            controls().child(projects(d, false)).child(quiet_btn(
                "project-add",
                move || tr("code.addProject"),
                d.pending,
                move || d.registration(None),
            )),
        ))
    };
    body.child(when(
        move || fields.source.with(Option::is_some),
        || caption(move || tr("code.confirmMessage")),
    ))
    .child(form_field(
        "code.title",
        text_input("task-title", "code.title", "", false, fields.title),
    ))
    .child(form_field(
        "code.goal",
        text_area("task-goal", "code.goal", "", fields.goal),
    ))
    .child(form_field(
        "code.criteria",
        text_area(
            "task-criteria",
            "code.criteria",
            "code.criteriaHint",
            fields.criteria,
        ),
    ))
    .child(form_field(
        "code.delivery",
        text_input(
            "task-delivery",
            "code.delivery",
            "code.deliveryHint",
            true,
            fields.delivery,
        ),
    ))
    .child(primary_btn(
        "task-save",
        move || tr("action.save"),
        move || {
            d.pending.get()
                || fields.project.with(Option::is_none)
                || fields.title.with(|s| s.trim().is_empty())
        },
        move || {
            let brief = Brief {
                title: fields.title.get_untracked().to_string(),
                goal: fields.goal.get_untracked().to_string(),
                criteria: fields
                    .criteria
                    .get_untracked()
                    .lines()
                    .map(String::from)
                    .collect(),
                delivery: optional(fields.delivery),
            };
            if let Some(task) = &edit {
                d.change(task, TaskChange::Edit(brief))
            } else if let Some(project) = fields.project.get_untracked() {
                d.submit(TaskAction::Create {
                    project,
                    brief,
                    source: fields.source.get_untracked(),
                    parent: None,
                })
            }
        },
    ))
}

fn detail(d: Desk, task: Task) -> impl IntoElement {
    let mut top = panel("task-detail").child(heading(task.brief.title.clone()));
    if let Some(p) = d.board.with_untracked(|b| {
        b.as_ref()?
            .projects
            .iter()
            .find(|p| p.id == task.project)
            .cloned()
    }) {
        top = top.child(caption(project_name(&p)));
    }
    if !task.dependencies.is_empty() {
        let count = task.dependencies.len();
        top = top.child(caption(move || trf!("code.waitsForTasks", count = count)));
    }
    if !task.brief.goal.is_empty() {
        top = top.child(label(task.brief.goal.clone()));
    }
    if let Some(Source::Message { thread, .. }) = &task.source {
        let name = d.store.read_untracked(|s| {
            s.threads
                .iter()
                .find(|t| t.id.as_ref() == thread)
                .map(|t| crate::conversation::thread_name(s, t))
        });
        let from = match name.filter(|name| !name.is_empty()) {
            Some(name) => SharedString::from(format!("{} · {name}", tr("code.fromMessage"))),
            None => tr("code.fromMessage"),
        };
        top = top.child(caption(from));
    }
    for item in &task.brief.criteria {
        top = top.child(label(format!("• {item}")));
    }
    if let Some(refname) = &task.brief.delivery {
        top = top.child(mono(refname.clone()));
    }
    let mut page = view()
        .app_class("gap-4")
        .child(top)
        .child(run_panel(d, task.clone()));
    if task.state != TaskState::Cancelled {
        page = page.child(when(
            move || d.inspected.get() && !d.running(),
            move || task_actions(d, task.clone()),
        ));
    }
    page
}

fn task_actions(d: Desk, task: Task) -> impl IntoElement {
    let edit = task.clone();
    let paused = task.state == TaskState::Paused;
    let pause = task.clone();
    let cancel = task.clone();
    let peers = task.clone();
    let others = computed(move || {
        d.board.with(|b| {
            b.as_ref()
                .map(|board| {
                    board
                        .tasks
                        .iter()
                        .filter(|t| {
                            t.project == peers.project
                                && t.id != peers.id
                                && (t.state != TaskState::Cancelled
                                    || peers.dependencies.contains(&t.id))
                        })
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let ordering = task.clone();
    view()
        .app_class("gap-4")
        .child(
            controls()
                .child(quiet_btn(
                    "task-edit",
                    move || tr("code.editTask"),
                    d.pending,
                    move || {
                        d.write(
                            Some(edit.clone()),
                            edit.brief.title.clone(),
                            edit.brief.goal.clone(),
                            edit.source.clone(),
                        )
                    },
                ))
                .child(quiet_btn(
                    "task-pause",
                    move || tr(if paused { "code.resume" } else { "code.pause" }),
                    d.pending,
                    move || {
                        d.change(
                            &pause,
                            if paused {
                                TaskChange::Resume
                            } else {
                                TaskChange::Pause {
                                    reason: String::new(),
                                }
                            },
                        )
                    },
                ))
                .child(dynamic(move || {
                    let first = ordering.clone();
                    let mut picks = vec![Pick::link("code.first", move || {
                        d.change(&first, TaskChange::Move { after: None })
                    })];
                    picks.extend(others.get().into_iter().map(|peer| {
                        let task = ordering.clone();
                        Pick::choice(peer.brief.title, false, move || {
                            d.change(
                                &task,
                                TaskChange::Move {
                                    after: Some(peer.id.clone()),
                                },
                            )
                        })
                    }));
                    pick_btn("task-move", true, tr("code.moveAfter"), picks)
                }))
                .child(btn(
                    "task-cancel",
                    move || tr("code.cancelTask"),
                    ButtonVariant::Ghost,
                    d.pending,
                    move || {
                        let task = cancel.clone();
                        confirm(
                            tr("code.cancelTask"),
                            Some(task.brief.title.clone().into()),
                            tr("code.cancelTask"),
                            move || d.change(&task, TaskChange::Cancel),
                        );
                    },
                )),
        )
        .child(dynamic(move || {
            let peers = others.get();
            if peers.is_empty() {
                return view().into_element();
            }
            let dependencies = task.dependencies.clone();
            let rows = rows().children(peers.into_iter().map(|peer| {
                let id = peer.id;
                let current = dependencies.contains(&id);
                let task = task.clone();
                let title = peer.brief.title;
                row().child(label(title.clone())).child(toggle_named(
                    "task-depend",
                    move || title.clone().into(),
                    current,
                    d.pending,
                    move |add| {
                        let mut on = task.dependencies.clone();
                        if add {
                            on.insert(id.clone());
                        } else {
                            on.remove(&id);
                        }
                        d.change(&task, TaskChange::Depend { on });
                    },
                ))
            }));
            section("code.depends", rows).into_element()
        }))
        .child(more(d))
}

fn is_active(p: Phase) -> bool {
    matches!(
        p,
        Phase::Preparing | Phase::Running | Phase::Stopping | Phase::Uncertain
    )
}

fn section_of(t: &Task, p: Option<Phase>) -> &'static str {
    match t.state {
        TaskState::Cancelled => "code.cancelled",
        TaskState::Paused => "code.paused",
        TaskState::Todo if p.is_some_and(is_active) => "status.working",
        TaskState::Todo if p == Some(Phase::Review) => "code.review",
        TaskState::Todo => "code.todo",
    }
}

fn phase(p: Phase) -> &'static str {
    match p {
        Phase::Preparing => "code.preparing",
        Phase::Running => "status.working",
        Phase::Stopping => "code.stopping",
        Phase::Stopped => "status.blocked",
        Phase::Failed => "status.failed",
        Phase::Uncertain => "code.uncertain",
        Phase::Review => "code.review",
    }
}

fn run_panel(d: Desk, task: Task) -> impl IntoElement {
    let inspect = task.clone();
    let run = task.clone();
    let available = task.state == TaskState::Todo && task.dependencies.is_empty();
    let report = computed(move || d.run.get());
    let thread =
        computed(move || report.with(|r| r.as_ref().map(|r| r.thread.clone()).unwrap_or_default()));
    view()
        .app_class("gap-3")
        .child(
            controls()
                .child(dynamic(move || {
                    if !available
                        || !d.inspected.get()
                        || d.running()
                        || d.active.with(Option::is_some)
                    {
                        return view().into_element();
                    }
                    let task = run.clone();
                    let (action, word) = d.run.with(|r| match r {
                        Some(previous) => (Action::Retry(previous.generation), "code.retryRun"),
                        None => (Action::Start, "code.startRun"),
                    });
                    primary_btn(
                        "task-start",
                        move || tr(word),
                        d.pending,
                        move || d.manage(task.clone(), action),
                    )
                    .into_element()
                }))
                .child(when(move || d.running(), move || d.safe_stop()))
                .child(quiet_btn(
                    "task-inspect",
                    move || tr("code.refresh"),
                    d.pending,
                    move || d.manage(inspect.clone(), Action::Inspect),
                )),
        )
        .child(when(
            move || thread.with(|t| !t.is_empty()),
            move || super::chat::task_attention(d.store, computed(move || thread.get().into())),
        ))
        .child(dynamic(move || {
            let Some(r) = report.get() else {
                return view().into_element();
            };
            let mut body = panel("task-execution").child(heading(tr(phase(r.phase))));
            if !r.summary.is_empty() {
                body = body.child(label(say(&r.summary)));
            }
            if !r.checkout.is_empty() {
                body = body.child(mono(r.checkout));
            }
            if !r.base.is_empty() {
                let short: String = r.base.chars().take(12).collect();
                body = body.child(mono(short));
            }
            if !r.check.is_empty() {
                body = body.child(section("code.checks", mono(r.check)));
            }
            if r.phase == Phase::Review {
                body = body.child(caption(move || tr("code.reviewScope")));
            }
            if !r.diff.is_empty() {
                body = body.child(section("code.changes", mono(r.diff)));
            }
            body.into_element()
        }))
}
