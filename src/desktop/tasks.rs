//! The desktop task board. Only the owning window may submit a command. A conversation
//! contributes a draft; choosing its project and saving it are separate user actions.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use nsh_core::prelude::*;
use nsh_core::time::unix_ms;
use nsh_design::{ButtonVariant, spinner, toast_error, toast_info};
use tokio::sync::oneshot;

mod automatic;
mod delivery;
mod pictures;
mod pull;
mod rebase;
mod review;
mod rules;
mod waiting;
mod work;

use super::nav::{Nav, new_id, sidebar_btn};
use crate::code::CodeStore;
use crate::managed::advance::{Next, Waits};
use crate::managed::{AGENTS_MAX, Action, Active, Phase, Report, Waiting, Work, WorkAction};
use crate::store::{BokiStore, DesktopTab};
use crate::tasks::{
    Answer, ApprovalOwner, Brief, Column, GitHubNumber, GitHubType, Project, Source, Step, Task,
    TaskAction, TaskChange, TaskCommand, TaskQuery, TaskState, TaskView,
};
use crate::trf;
use crate::ui::{
    Pick, bar, bar_title, btn, caption, column, confirm, folder_input, form_field, heading,
    icon_btn, label, mono, notice, panel, pick_btn, primary_btn, quiet_btn, row, row_text, rows,
    say, section, text_area, text_input, toggle_named, tr,
};

const PAGE: usize = 30;
/// While something runs.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// While something waits, maybe for hours. A look can ask GitHub, so no sooner than the window does.
const LOOK_SELDOM: Duration = Duration::from_secs(45);

#[derive(Clone, PartialEq, Eq)]
enum Screen {
    Board,
    Project,
    Write,
    Detail(Box<Task>),
    Rules(Box<Project>),
}

impl Screen {
    /// The task may have changed in between.
    fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Detail(a), Self::Detail(b)) => a.id == b.id,
            (a, b) => a == b,
        }
    }
}

#[derive(Clone, Copy)]
struct Draft {
    edit: Signal<Option<Task>>,
    source: Signal<Option<Source<GitHubNumber>>>,
    github: Signal<SharedString>,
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
    remotes: Signal<Option<(String, Vec<String>)>>,
    target: Signal<SharedString>,
    preview: Signal<Option<Project>>,
    resume: Signal<bool>,
}

type Printed = Result<SharedString, SharedString>;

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
    work: Signal<Option<Work>>,
    /// The version that the user is about to send back, as it was then.
    back: Signal<Option<Box<Work>>>,
    pull: pull::Form,
    reason: Signal<SharedString>,
    /// What Boki wrote into it. The user has not touched it while they are the same.
    offered: Stored<SharedString>,
    /// The result that is open, and what its check printed once that is read.
    opened: Signal<Option<(String, Option<Printed>)>>,
    /// Whether the list of what Boki did by itself is open.
    steps: Signal<bool>,
    rules: rules::Form,
    /// The runs that have a place, as this window last heard.
    active: Signal<Vec<Active>>,
    approval_owners: Signal<BTreeMap<String, ApprovalOwner>>,
    approval_projects: Signal<BTreeMap<String, String>>,
    /// The tasks that are unknown or have failed, as this window last heard, and for whom.
    waits: Signal<(Option<u64>, Vec<Waiting>)>,
    /// The time of the last look: a limit resets while its tasks still wait.
    looked_at: Signal<u64>,
    /// The tasks that the Inbox shows one by one under their limit. The time of a limit can change by
    /// seconds when one of its tasks goes on, and that must not close it.
    unfolded: Signal<BTreeSet<String>>,
    inspected: Signal<bool>,
    generation: Stored<u64>,
    opening: Stored<u64>,
}

/// None: there is no id for it, and the user knows.
fn command(action: TaskAction) -> Option<TaskCommand> {
    let request = new_id("task");
    if request.is_err() {
        toast_error(tr("code.hostGone"));
    }
    let request = request.ok()?;
    Some(TaskCommand { request, action })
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
                github: field(),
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
                remotes: signal(None),
                target: field(),
                preview: signal(None),
                resume: signal(false),
            },
            pending: signal(false),
            failure: signal(None),
            run: signal(None),
            work: signal(None),
            back: signal(None),
            pull: pull::Form::new(),
            reason: field(),
            offered: stored(SharedString::default()),
            opened: signal(None),
            steps: signal(false),
            rules: rules::Form::new(),
            active: signal(vec![]),
            approval_owners: signal(BTreeMap::new()),
            waits: signal((None, vec![])),
            looked_at: signal(unix_ms() as u64),
            unfolded: signal(BTreeSet::new()),
            approval_projects: signal(BTreeMap::new()),
            inspected: signal(false),
            generation: stored(0),
            opening: stored(0),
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

    pub fn compose(
        self,
        code: CodeStore,
        title: String,
        goal: String,
        source: Option<Source<GitHubNumber>>,
    ) {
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

    fn write(
        self,
        edit: Option<Task>,
        title: String,
        goal: String,
        source: Option<Source<GitHubNumber>>,
    ) {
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
        d.github.set(SharedString::default());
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
        r.remotes.set(None);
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
        self.work.set(None);
        self.back.set(None);
        self.pull.clear();
        self.reason.set(SharedString::default());
        self.offered.replace(SharedString::default());
        self.opened.set(None);
        self.steps.set(false);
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
                            old.stages.append(&mut view.stages);
                            view.stages = old.stages;
                            old.queued.append(&mut view.queued);
                            view.queued = old.queued;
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
        let rules = matches!(action, TaskAction::Rules { .. });
        let registration = matches!(
            action,
            TaskAction::Confirm { .. } | TaskAction::Rebind { .. }
        );
        let Some(command) = command(action) else {
            return;
        };
        self.pending.set(true);
        self.owner.run(|| {
            spawn(async move {
                let result = ask(|answer| self.store.task_command(command, answer)).await;
                self.pending.set(false);
                match result {
                    Ok(_) if rules => match self.rules.from.get_untracked() {
                        Some(task) => self.look_at(task),
                        None => {
                            self.go(Screen::Board);
                            self.load(false);
                        }
                    },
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
        r.preview.set(None);
        let same_folder = r
            .remotes
            .with_untracked(|seen| seen.as_ref().is_some_and(|(at, _)| at == &folder));
        let from_this_checkout = r.change.with_untracked(|project| {
            project
                .as_ref()
                .is_some_and(|project| project.root == folder)
        });
        let remote = remote.filter(|_| same_folder || from_this_checkout);
        self.pending.set(true);
        self.failure.set(None);
        self.owner.run(|| {
            spawn(async move {
                let listed = ask(|answer| self.store.project_remotes(folder.clone(), answer)).await;
                if original != values() {
                    self.pending.set(false);
                    return;
                }
                let listed = match listed {
                    Ok(listed) => listed,
                    Err(error) => {
                        self.pending.set(false);
                        self.failure.set(Some(error));
                        return;
                    }
                };
                let selected = remote.filter(|remote| listed.contains(remote));
                let selected = selected.or_else(|| (listed.len() == 1).then(|| listed[0].clone()));
                if selected.is_none() {
                    r.remote.set(SharedString::default());
                    r.remotes.set(Some((folder, listed.clone())));
                    self.pending.set(false);
                    self.failure.set(Some(tr(if listed.is_empty() {
                        "code.noRemotes"
                    } else {
                        "code.remoteHint"
                    })));
                    return;
                }
                r.remotes.set(Some((folder.clone(), listed)));
                let result =
                    ask(|answer| self.store.preview_project(folder, selected, target, answer))
                        .await;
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
            .with(|r| r.as_ref().is_some_and(|r| r.phase.is_open()))
    }

    /// None: nothing goes on, neither the run nor a check, a reviewer, a merge, the end of a working
    /// copy or what Boki does next by itself.
    fn look_again(self) -> Option<Duration> {
        self.work.with(|work| {
            let work = work.as_ref();
            let is_busy = work.is_some_and(|work| {
                work.checking.is_some()
                    || work.checks_wait.is_some()
                    || review::is_open(work)
                    || delivery::is_busy(work)
                    || pull::is_busy(work)
            });
            match work.map(|work| &work.automatic.next) {
                _ if self.running() || is_busy => Some(LOOK_EVERY),
                Some(Next::Runs { .. } | Next::Now(_)) => Some(LOOK_EVERY),
                Some(Next::Waits(..)) => Some(LOOK_SELDOM),
                // It can start once another one has finished.
                _ if work.is_some_and(|it| may_run(it) && !it.automatic.has_room) => {
                    Some(LOOK_SELDOM)
                }
                _ => None,
            }
        })
    }

    /// The findings are there to start from, unless the user has written something.
    fn open_back(self) {
        let work = self.work.get_untracked();
        if self.reason.get_untracked() == self.offered.get() {
            let reason = work.as_ref().map(review::reason).unwrap_or_default();
            self.offered.replace(reason.clone());
            self.reason.set(reason);
        }
        self.back.set(work.map(Box::new));
    }

    /// Without the findings above it. Boki hands them over itself, as the words of the reviewers.
    fn own_reason(self) -> String {
        let (reason, offered) = (self.reason.get_untracked(), self.offered.get());
        let rest = reason.trim().strip_prefix(offered.trim());
        let rest = rest.filter(|rest| rest.is_empty() || rest.starts_with('\n'));
        rest.unwrap_or(&reason).trim().to_owned()
    }

    fn can_open_task(self, code: CodeStore) -> bool {
        if !untracked(|| super::code::tasks_ready(code)) {
            return false;
        }
        if self.pending.get_untracked() {
            toast_info(tr("code.waitForBoard"));
            return false;
        }
        true
    }

    pub(super) fn open_found_task(self, code: CodeStore, id: String) {
        if !self.can_open_task(code) {
            return;
        }
        let generation = self.generation.get();
        let opening = self.opening.get() + 1;
        self.opening.replace(opening);
        let identity = untracked(|| code.identity());
        self.owner.run(|| {
            spawn(async move {
                let found = ask(|answer| self.store.work(id, WorkAction::Look, answer)).await;
                if self.generation.get() != generation
                    || self.opening.get() != opening
                    || untracked(|| code.identity()) != identity
                    || self.store.read_untracked(|s| s.desktop_tab) != DesktopTab::Code
                    || !untracked(|| super::code::tasks_ready(code))
                    || self.pending.get_untracked()
                {
                    return;
                }
                match found {
                    Ok(work) => {
                        code.to_inbox();
                        self.open.set(true);
                        self.store.set_desktop_tab(DesktopTab::Code);
                        self.look_at(work.basis.task);
                    }
                    Err(error) => {
                        toast_error(error);
                    }
                }
            })
        });
    }

    fn look_at(self, task: Task) {
        self.go(Screen::Detail(Box::new(task.clone())));
        self.manage(task, Action::Inspect);
    }

    /// Does it, and goes on looking.
    fn act(self, task: &Task, action: WorkAction) {
        if self.pending.get_untracked() {
            return;
        }
        let generation = self.generation.get() + 1;
        self.generation.replace(generation);
        self.failure.set(None);
        self.pending.set(true);
        let (task, clears) = (task.clone(), matches!(action, WorkAction::SendBack { .. }));
        self.owner.run(|| {
            spawn(async move {
                let id = task.id.clone();
                let done = ask(|answer| self.store.work(id, action, answer)).await;
                if self.generation.get() != generation {
                    return;
                }
                self.pending.set(false);
                self.back.set(None);
                self.pull.close();
                let refused = match done {
                    Ok(work) => {
                        if clears {
                            self.reason.set(SharedString::default());
                            self.offered.replace(SharedString::default());
                        }
                        self.work.set(Some(work));
                        None
                    }
                    Err(error) => Some(error),
                };
                self.follow(task.id, task.revision, Action::Inspect, refused);
            })
        });
    }

    fn open_output(self, task: &str, evidence: Option<String>) {
        self.opened.set(evidence.clone().map(|id| (id, None)));
        let (Some(evidence), task) = (evidence, task.to_owned()) else {
            return;
        };
        self.owner.run(|| {
            spawn(async move {
                let id = evidence.clone();
                let read = ask(|answer| self.store.check_output(task, id, answer)).await;
                let read = read.map(SharedString::from);
                self.opened.update(|open| {
                    if let Some((_, printed)) = open.as_mut().filter(|(of, _)| *of == evidence) {
                        *printed = Some(read);
                    }
                });
            })
        });
    }

    fn manage(self, task: Task, action: Action) {
        self.run_action(task.id, task.revision, action);
    }

    fn run_action(self, id: String, revision: u64, action: Action) {
        self.follow(id, revision, action, None);
    }

    /// Does it, and looks for as long as something runs. `refused` is why the last press did nothing.
    /// It stays on the page until the next one.
    fn follow(self, id: String, revision: u64, action: Action, mut refused: Option<SharedString>) {
        if self.pending.get_untracked() {
            return;
        }
        let stopping = matches!(action, Action::Stop(_));
        let generation = self.generation.get() + 1;
        self.generation.replace(generation);
        self.failure.set(refused.clone());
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
                    let phase;
                    let mut trouble = None;
                    let on_page = || {
                        self.screen.with_untracked(
                            |page| matches!(page, Screen::Detail(task) if task.id == id),
                        )
                    };
                    match result {
                        Ok(report) => {
                            phase = report.as_ref().map(|r| r.phase);
                            let mut active = self.active.get_untracked();
                            active.retain(|(at, ..)| *at != id);
                            if let Some(r) = report.as_ref().filter(|r| r.phase.is_active()) {
                                active.push((id.clone(), revision, r.generation));
                            }
                            if self.active.with_untracked(|old| *old != active) {
                                self.active.set(active);
                            }
                            if on_page() {
                                if self.run.with_untracked(|run| *run != report) {
                                    self.run.set(report);
                                }
                                let task = id.clone();
                                let look = |answer| self.store.work(task, WorkAction::Look, answer);
                                let work = ask(look).await;
                                if self.generation.get() != generation {
                                    return;
                                }
                                match work {
                                    // The page stands still while nothing happens.
                                    Ok(work) => {
                                        if self
                                            .work
                                            .with_untracked(|old| old.as_ref() != Some(&work))
                                        {
                                            self.work.set(Some(work));
                                        }
                                        self.inspected.set(true);
                                    }
                                    Err(error) => trouble = Some(error),
                                }
                            } else if !stopping {
                                return;
                            }
                        }
                        // The page may be behind: that can be why.
                        Err(error) if next != Action::Inspect => {
                            self.failure.set(Some(error.clone()));
                            refused = Some(error);
                            next = Action::Inspect;
                            continue;
                        }
                        // The last phase is no reason to go on asking.
                        Err(error) => (phase, trouble) = (None, Some(error)),
                    }
                    let shown = refused.clone().or(trouble);
                    if self.failure.with_untracked(|old| *old != shown) {
                        self.failure.set(shown);
                    }
                    let wait = if on_page() {
                        untracked(|| self.look_again())
                    } else {
                        phase.filter(|phase| phase.is_active()).map(|_| LOOK_EVERY)
                    };
                    let Some(wait) = wait else { return };
                    let wait = match phase {
                        Some(Phase::Stopping) => Duration::from_millis(250),
                        _ => wait,
                    };
                    tokio::time::sleep(wait).await;
                    if self.generation.get() != generation {
                        return;
                    }
                    next = Action::Inspect;
                }
            })
        });
    }

    fn pending_approval_threads(self) -> BTreeMap<String, String> {
        self.store.read(|s| {
            s.pending_approvals
                .iter()
                .filter(|(thread, _)| crate::managed::owns(thread))
                .map(|(thread, ask)| (thread.to_string(), ask.attempt_id.to_string()))
                .collect()
        })
    }

    fn remember_approvals(self, view: &TaskView) {
        self.approval_projects.set(
            view.projects
                .iter()
                .map(|p| (p.id.clone(), p.root.clone()))
                .collect(),
        );
        self.approval_owners.set(view.approval_owners.clone());
    }

    pub(super) fn track_approvals(self, code: CodeStore) {
        let pending = computed(move || self.pending_approval_threads());
        let ready = computed(move || super::code::tasks_ready(code).then(|| code.identity()));
        let requests = stored(0u64);
        effect(move || {
            let expected = pending.get();
            let request = requests.get() + 1;
            requests.replace(request);
            let current_identity = ready.get();
            self.approval_owners.update(|owners| {
                owners.retain(|thread, owner| {
                    current_identity == Some(owner.identity)
                        && expected.get(thread) == Some(&owner.attempt)
                })
            });
            let Some(identity) = current_identity.filter(|_| !expected.is_empty()) else {
                self.approval_projects.set(BTreeMap::new());
                return;
            };
            // A board refresh can prompt a fresh lookup, but its slower response
            // must never overwrite the current attempt's approval ownership.
            self.board.with(|_| ());
            self.owner.run(|| {
                spawn(async move {
                    let current = || {
                        requests.get() == request
                            && pending.get_untracked() == expected
                            && ready.get_untracked() == Some(identity)
                    };
                    while current() {
                        let answer = ask(|answer| {
                            self.store.tasks(
                                TaskQuery {
                                    approvals_only: true,
                                    limit: 1,
                                    ..Default::default()
                                },
                                answer,
                            )
                        })
                        .await;
                        if !current() {
                            return;
                        }
                        if let Ok(view) = answer
                            && view
                                .approval_owners
                                .values()
                                .all(|owner| owner.identity == identity)
                        {
                            self.remember_approvals(&view);
                            // A pending event can precede its durable launch. Keep matching
                            // owners visible while the missing association catches up.
                            if expected.iter().all(|(thread, attempt)| {
                                view.approval_owners
                                    .get(thread)
                                    .is_some_and(|owner| &owner.attempt == attempt)
                            }) {
                                return;
                            }
                        }
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                })
            });
        });
    }

    fn waiting_tasks(self) -> BTreeMap<String, (Task, usize, SharedString)> {
        self.approval_owners.with(|owners| {
            self.store.read(|state| {
                let mut waiting = BTreeMap::new();
                for (thread, owner) in owners {
                    let Some(ask) = state
                        .pending_approvals
                        .get(thread.as_str())
                        .filter(|ask| ask.attempt_id.as_ref() == owner.attempt)
                    else {
                        continue;
                    };
                    let (_, count, _) = waiting
                        .entry(owner.task.id.clone())
                        .or_insert_with(|| (owner.task.clone(), 0, ask.target.clone()));
                    *count += 1;
                }
                waiting
            })
        })
    }

    pub fn waiting(self) -> usize {
        self.waiting_tasks().len() + self.problem_count(None)
    }

    fn waiting_project(self, task: &Task, project: Option<&str>) -> bool {
        project.is_none_or(|only| {
            self.approval_projects
                .with(|projects| projects.get(&task.project).is_some_and(|root| root == only))
        })
    }

    pub(super) fn waiting_in_filter(self, project: Option<String>) -> bool {
        self.waiting_tasks()
            .into_values()
            .any(|(task, _, _)| self.waiting_project(&task, project.as_deref()))
    }

    pub(super) fn has_problems(self, project: Option<String>) -> bool {
        self.problem_count(project.as_deref()) > 0
    }

    pub(super) fn waiting_elsewhere(self, project: Option<String>) -> usize {
        self.waiting_tasks()
            .into_values()
            .filter(|(task, _, _)| !self.waiting_project(task, project.as_deref()))
            .count()
            + self.problems_elsewhere(project.as_deref())
    }

    pub(super) fn inbox_rows(self, code: CodeStore) -> impl IntoElement {
        dynamic(move || {
            let project = code.project();
            view()
                .children(
                    self.waiting_tasks()
                        .into_values()
                        .filter(|(task, _, _)| self.waiting_project(task, project.as_deref()))
                        .map(|(task, count, target)| {
                            let mut detail = vec![tr("status.needsYou").to_string()];
                            if count > 1 {
                                detail
                                    .push(trf!("code.pendingApprovals", count = count).to_string());
                            } else if !target.is_empty() {
                                detail.push(say(&target).to_string());
                            }
                            let root = self
                                .approval_projects
                                .with(|projects| projects.get(&task.project).cloned());
                            if let Some(root) = root {
                                detail.push(code.read(|s| s.project_name(&root)));
                            }
                            let line = crate::ui::Line {
                                title: computed({
                                    let title = task.brief.title.clone();
                                    move || title.clone().into()
                                }),
                                detail: computed({
                                    let detail = SharedString::from(detail.join(" · "));
                                    move || detail.clone()
                                }),
                                look: computed(|| {
                                    crate::ui::thread_look(crate::store::ThreadStatus::NeedsYou)
                                }),
                                unread: computed(|| false),
                                selected: computed(|| false),
                            };
                            crate::ui::line_row(
                                "code-task-inbox-row",
                                line,
                                false,
                                crate::ui::icon_tile("square-kanban"),
                                view(),
                                move || {
                                    if !self.can_open_task(code)
                                        || !untracked(|| {
                                            self.waiting_tasks().contains_key(&task.id)
                                        })
                                    {
                                        return;
                                    }
                                    code.to_inbox();
                                    self.open.set(true);
                                    self.store.set_desktop_tab(DesktopTab::Code);
                                    self.look_at(task.clone());
                                },
                            )
                        })
                        .collect::<Vec<_>>(),
                )
                .into_element()
        })
    }

    /// Recovery belongs to the unavailable page. Do not load the board or replace a
    /// newer attempt that reached this window while the Host was answering.
    pub(super) fn recover_active(self, code: CodeStore) {
        let generation = self.generation.get();
        let previous = self.active.get_untracked();
        spawn(async move {
            let Ok(active) = ask(|answer| self.store.active_code_tasks(answer)).await else {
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

    /// The unavailable page has no project data. The Host can still stop its live batch,
    /// including after the user navigates away from the task that requested it.
    pub(super) fn safe_review_stop(self) -> impl IntoElement {
        use crate::managed::ReviewRecovery;
        let active = signal(None);
        let busy = signal(false);
        spawn(async move {
            if let Ok(handle) =
                ask(|answer| self.store.review_recovery(ReviewRecovery::Current, answer)).await
            {
                active.set(handle);
            }
        });
        dynamic(move || {
            let Some(handle) = active.get() else {
                return view().into_element();
            };
            quiet_btn(
                "code-stop-reviews",
                move || tr("work.stopReviews"),
                busy,
                move || {
                    let stop = ReviewRecovery::Stop(handle.clone());
                    busy.set(true);
                    spawn(async move {
                        let result = ask(|answer| self.store.review_recovery(stop, answer)).await;
                        busy.set(false);
                        match result {
                            Ok(handle) => active.set(handle),
                            Err(error) => {
                                toast_error(error);
                                if let Ok(handle) = ask(|answer| {
                                    self.store.review_recovery(ReviewRecovery::Current, answer)
                                })
                                .await
                                {
                                    active.set(handle);
                                }
                            }
                        }
                    });
                },
            )
            .into_element()
        })
    }

    pub(super) fn safe_pause(self) -> impl IntoElement {
        automatic::safe_pause(self)
    }

    /// Capture the displayed attempt in the button. A later attempt must never receive
    /// a click that was meant for this one.
    fn stop_this(self, task: Task) -> impl IntoElement {
        let attempt = computed(move || {
            let of = |run: &Option<Report>| run.as_ref().map(|it| it.generation);
            self.running().then(|| self.run.with(of)).flatten()
        });
        dynamic(move || {
            let Some(attempt) = attempt.get() else {
                return view().into_element();
            };
            let task = task.clone();
            quiet_btn(
                "task-stop",
                move || tr("code.stopActive"),
                self.pending,
                move || self.manage(task.clone(), Action::Stop(attempt)),
            )
            .into_element()
        })
    }

    /// For the unavailable page, which can't name the tasks: all of them, as they were shown.
    pub fn safe_stop(self) -> impl IntoElement {
        dynamic(move || {
            let shown = self.active.get();
            let count = shown.len();
            if count == 0 {
                return view().into_element();
            }
            let word = move || match count {
                1 => tr("code.stopActive"),
                _ => trf!("code.stopAllActive", count = count),
            };
            quiet_btn("task-stop", word, self.pending, move || {
                self.stop_all(shown.clone());
            })
            .into_element()
        })
    }

    /// Asks each of them to stop, and looks until they have.
    fn stop_all(self, shown: Vec<Active>) {
        if self.pending.get_untracked() {
            return;
        }
        let generation = self.generation.get() + 1;
        self.generation.replace(generation);
        self.pending.set(true);
        self.owner.run(|| {
            spawn(async move {
                for (id, revision, attempt) in &shown {
                    let stop = Action::Stop(*attempt);
                    let manage = |answer| self.store.manage(id.clone(), *revision, stop, answer);
                    let on_page =
                        |page: &Screen| matches!(page, Screen::Detail(task) if task.id == *id);
                    match ask(manage).await {
                        Ok(Some(report)) if self.screen.with_untracked(on_page) => {
                            self.run.set(Some(report));
                        }
                        Ok(_) => {}
                        Err(error) => {
                            toast_error(error);
                        }
                    }
                }
                self.pending.set(false);
                loop {
                    let now = ask(|answer| self.store.active_code_tasks(answer)).await;
                    if self.generation.get() != generation {
                        return;
                    }
                    if let Ok(now) = now {
                        let is_over = !now.iter().any(|it| shown.contains(it));
                        self.active.set(now);
                        if is_over {
                            // The page that comes back shows how the run ended.
                            if self.running()
                                && let Screen::Detail(task) = self.screen.get_untracked()
                            {
                                self.manage(*task, Action::Inspect);
                            }
                            return;
                        }
                    }
                    tokio::time::sleep(LOOK_EVERY).await;
                    if self.generation.get() != generation {
                        return;
                    }
                }
            })
        });
    }
}

pub fn page(nav: Nav, code: CodeStore) -> impl IntoElement {
    let d = nav.tasks;
    let page = element_ref();
    let shown = stored(d.screen.get_untracked());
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
                                } else if let Some(task) =
                                    d.rules.from.get_untracked().filter(|_| {
                                        matches!(d.screen.get_untracked(), Screen::Rules(_))
                                    })
                                {
                                    d.look_at(task)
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
                        Screen::Rules(_) => "rules.title",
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
        .child(
            view()
                .app_class("px-5")
                .child(super::code::last_confirmed(code)),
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
            // One scroll view shows them all, so another screen would begin where the last one was.
            if !shown.replace(screen.clone()).is_same(&screen) {
                request_animation_frame(move |_| page.scroll_to(Point::default(), false));
            }
            untracked(move || {
                let content = match screen {
                    Screen::Board => list(d).into_element(),
                    Screen::Project => registration(d).into_element(),
                    Screen::Write => draft(d).into_element(),
                    Screen::Detail(task) => detail(d, *task).into_element(),
                    Screen::Rules(project) => rules::page(d, *project).into_element(),
                };
                scroll()
                    .element_ref(&page)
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

fn project_for_board(p: &Project, needs_check: bool) -> SharedString {
    if needs_check {
        format!("{} · {}", project_name(p), tr("code.projectUnverified")).into()
    } else {
        project_name(p)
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
                let needs_check = board.projects_needing_verification.contains(&p.id);
                let name = project_for_board(&p, needs_check);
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
                    .disabled(!filter && (p.binding.is_none() || needs_check)),
                );
            }
        }
        pick_btn("board-project", false, label, picks)
    })
}

fn controls() -> View {
    view().app_class("max-w-full flex-row flex-wrap items-center gap-2")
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
        .child(automatic::pause(d))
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
                let needs_check = board.projects_needing_verification.contains(&p.id);
                if filter.as_ref() == Some(&p.id)
                    || (filter.is_none() && (p.binding.is_none() || needs_check))
                {
                    let project = p.clone();
                    let rules = p.clone();
                    list = list.child(
                        rows().child(
                            row()
                                .child(row_text(
                                    project_for_board(p, needs_check),
                                    automatic::beside(
                                        &board,
                                        &p.id,
                                        p.target.as_deref().unwrap_or_default(),
                                    ),
                                ))
                                .child(quiet_btn(
                                    "project-rules",
                                    move || tr("rules.open"),
                                    move || d.pending.get() || needs_check,
                                    move || d.rules_of(rules.clone()),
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
                    done = counts.done,
                    paused = counts.paused,
                    cancelled = counts.cancelled
                )
            }));
            let waiting_tasks = d.waiting_tasks();
            for word in [
                "status.working",
                "code.review",
                "code.todo",
                "code.done",
                "code.paused",
                "code.cancelled",
            ] {
                let items = board
                    .tasks
                    .iter()
                    .filter(|t| section_of(t, &board) == word)
                    .map(|task| {
                        let t = task.clone();
                        let project = board
                            .projects
                            .iter()
                            .find(|p| p.id == t.project)
                            .map_or_else(|| tr("code.unbound"), project_name);
                        // Once there is a version, that tells more than its run.
                        let stage = board.stages.get(&t.id).map(|it| work::stage(*it));
                        let phase = board.phases.get(&t.id).map(|it| (*it, phase(*it)));
                        let waits = waiting_tasks.contains_key(&t.id);
                        let state = match (stage, phase) {
                            (_, Some((Phase::Running, _))) if waits => Some("status.needsYou"),
                            (Some(stage), Some((Phase::Ended, _))) => Some(stage),
                            (stage, phase) => phase.map(|(_, word)| word).or(stage),
                        };
                        let other = board.other_runs.contains(&t.id);
                        let state = if other {
                            Some("code.otherBoki")
                        } else if board.queued.contains(&t.id) {
                            Some("queue.queued")
                        } else {
                            state
                        };
                        let detail = if let Some(state) = state {
                            format!("{} · {}", tr(state), project).into()
                        } else if t.pause_reason.is_empty() {
                            project
                        } else {
                            format!("{} · {}", project, t.pause_reason).into()
                        };
                        let mut line = row();
                        if matches!(board.stages.get(&t.id), Some(crate::tasks::Stage::ToAccept)) {
                            line = line.child(pictures::preview(d, t.id.clone(), None));
                        }
                        line.child(row_text(t.brief.title.clone(), detail))
                            .child(quiet_btn(
                                "task-open",
                                move || tr("action.open"),
                                d.pending,
                                move || d.look_at(t.clone()),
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
        .child(dynamic(move || {
            let folder = r.folder.get();
            let Some((_, remotes)) = r.remotes.get().filter(|(at, _)| at == folder.trim()) else {
                return view().into_element();
            };
            if remotes.len() < 2 {
                return view().into_element();
            }
            let selected = r.remote.get();
            let label = if selected.is_empty() {
                tr("code.remoteHint")
            } else {
                selected.clone()
            };
            let picks = remotes
                .into_iter()
                .map(|remote| {
                    Pick::choice(remote.clone(), remote == selected.as_ref(), move || {
                        r.remote.set(remote.clone().into())
                    })
                })
                .collect();
            form_field(
                "code.remote",
                pick_btn("project-remote", false, label, picks),
            )
            .into_element()
        }))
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
    let from_message = fields.source.get_untracked().is_some();
    let body = if edit.is_none() && !from_message {
        body.child(form_field(
            "code.githubNumber",
            text_input(
                "task-github",
                "code.githubNumber",
                "code.githubNumberHint",
                true,
                fields.github,
            ),
        ))
    } else {
        body
    };
    body.child(when(
        move || from_message,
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
        move || {
            tr(if from_message {
                "code.adoptDraft"
            } else {
                "action.save"
            })
        },
        move || {
            d.pending.get()
                || fields.project.with(|id| {
                    id.as_ref().is_none_or(|id| {
                        d.board.with(|board| {
                            board.as_ref().is_none_or(|board| {
                                !board
                                    .projects
                                    .iter()
                                    .any(|p| p.id == *id && p.binding.is_some())
                                    || board.projects_needing_verification.contains(id)
                            })
                        })
                    })
                })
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
                let source = match optional(fields.github) {
                    None => fields.source.get_untracked(),
                    Some(input) => {
                        let Ok(number) = input.parse::<i32>() else {
                            toast_error(tr("said.taskGithubNumber"));
                            return;
                        };
                        Some(Source::GitHub(GitHubNumber { number }))
                    }
                };
                d.submit(TaskAction::Create {
                    project,
                    brief,
                    source,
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
    let before = computed(move || {
        d.work
            .with(|it| it.as_ref().map_or(0, |it| it.automatic.before.len()))
    });
    top = top.child(when(
        move || before.get() > 0,
        move || caption(move || trf!("code.waitsForTasks", count = before.get())),
    ));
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
    if let Some(Source::GitHub(object)) = &task.source {
        let (kind, number) = (object.object_type, object.number);
        top = top.child(caption(move || match kind {
            GitHubType::Issue => trf!("code.githubIssue", number = number),
            GitHubType::PullRequest => trf!("code.githubPr", number = number),
        }));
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
        .child(work::panel(d, task.clone()))
        .child(run_panel(d, task.clone()));
    if task.state != TaskState::Cancelled {
        let running = task.clone();
        page = page
            .child(when(
                move || {
                    d.inspected.get()
                        && d.run
                            .with(|run| run.as_ref().is_some_and(|r| r.phase == Phase::Running))
                },
                move || pause_button(d, running.clone()),
            ))
            .child(when(
                move || d.inspected.get() && !d.running(),
                move || task_actions(d, task.clone()),
            ));
    }
    page
}

fn pause_button(d: Desk, pause: Task) -> impl IntoElement {
    let paused = pause.state == TaskState::Paused;
    quiet_btn(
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
    )
}

fn task_actions(d: Desk, task: Task) -> impl IntoElement {
    let edit = task.clone();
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
                            None,
                        )
                    },
                ))
                .child(pause_button(d, pause))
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
            let known = others.get().into_iter();
            let mut peers: Vec<_> = known.map(|it| (it.id, it.brief.title)).collect();
            // One that this Boki can't read is only known by its id, and can still be let go of.
            let unread = task.dependencies.iter().cloned();
            peers.extend(unread.map(|id| (id.clone(), id)));
            let mut known = BTreeSet::new();
            peers.retain(|(id, _)| known.insert(id.clone()));
            if peers.is_empty() {
                return view().into_element();
            }
            let dependencies = task.dependencies.clone();
            let rows = rows().children(peers.into_iter().map(|(id, title)| {
                let current = dependencies.contains(&id);
                let task = task.clone();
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

fn section_of(t: &Task, board: &TaskView) -> &'static str {
    let (phase, stage) = (board.phases.get(&t.id), board.stages.get(&t.id));
    match Column::of(t.state, phase.copied(), stage.copied()) {
        Column::Working => "status.working",
        Column::Review => "code.review",
        Column::Todo => "code.todo",
        Column::Done => "code.done",
        Column::Paused => "code.paused",
        Column::Cancelled => "code.cancelled",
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
        Phase::Collecting => "code.collecting",
        Phase::Held => "code.held",
        Phase::Ended => "code.runEnded",
    }
}

fn may_run(work: &Work) -> bool {
    work.verdict.candidate.is_none() && work.verdict.steps.contains(&Step::Submit)
}

/// All tasks that this one waits for are finished.
fn before_is_done(d: Desk) -> bool {
    d.work
        .with(|it| it.as_ref().is_some_and(|it| it.automatic.before.is_empty()))
}

fn run_panel(d: Desk, task: Task) -> impl IntoElement {
    let inspect = task.clone();
    let run = task.clone();
    let again = task.clone();
    let available = task.state == TaskState::Todo;
    let queue = task.clone();
    let stop = task.clone();
    let report = computed(move || d.run.get());
    // A version is sent back first.
    let is_free = computed(move || {
        available
            && d.inspected.get()
            && !d.running()
            && d.work.with(|it| it.as_ref().is_some_and(may_run))
    });
    let may_start = computed(move || {
        before_is_done(d)
            && d.work
                .with(|it| it.as_ref().is_some_and(|it| it.automatic.has_room))
    });
    // Only what is in the way of a start that nothing else is in the way of.
    let is_full = computed(move || {
        available
            && !d.running()
            && before_is_done(d)
            && d.work.with(|it| {
                let it = it.as_ref();
                it.is_some_and(|it| {
                    let says_so = matches!(it.automatic.next, Next::Waits(_, Waits::Agent));
                    may_run(it) && !it.automatic.has_room && !says_so
                })
            })
    });
    let next = computed(move || {
        if !is_free.get() {
            return None;
        }
        d.run.with(|r| match r {
            // It needs no agent, nor what comes before the task.
            Some(r) if r.phase == Phase::Held => {
                Some((Action::Collect(r.generation), "code.collectAgain"))
            }
            _ if !may_start.get() => None,
            Some(r) => Some((Action::Retry(r.generation), "code.retryRun")),
            None => Some((Action::Start, "code.startRun")),
        })
    });
    // Another run is a way out when Boki can't take what the last one left.
    let held = computed(move || match next.get() {
        Some((Action::Collect(generation), _)) if may_start.get() => Some(generation),
        _ => None,
    });
    let gone = computed(move || {
        d.work
            .with(|it| it.as_ref().is_some_and(delivery::copy_is_gone))
    });
    // What Boki put on a new base is another change than the run has left.
    let rebased = computed(move || {
        let work = d.work.get()?;
        Some((work.verdict.candidate?.base, work.rebased?))
    });
    let thread =
        computed(move || report.with(|r| r.as_ref().map(|r| r.thread.clone()).unwrap_or_default()));
    view()
        .app_class("gap-3")
        .child(
            controls()
                .child(when(
                    move || next.get().is_some(),
                    move || {
                        let word = move || tr(next.get().map_or("code.startRun", |it| it.1));
                        let task = run.clone();
                        primary_btn("task-start", word, d.pending, move || {
                            if let Some((action, _)) = next.get_untracked() {
                                d.manage(task.clone(), action)
                            }
                        })
                    },
                ))
                .child(when(
                    move || held.get().is_some(),
                    move || {
                        let task = again.clone();
                        quiet_btn(
                            "task-again",
                            move || tr("code.retryRun"),
                            d.pending,
                            move || {
                                if let Some(generation) = held.get_untracked() {
                                    d.manage(task.clone(), Action::Retry(generation))
                                }
                            },
                        )
                    },
                ))
                .child(automatic::queue_button(d, queue))
                .child(d.stop_this(stop))
                .child(quiet_btn(
                    "task-inspect",
                    move || tr("code.refresh"),
                    d.pending,
                    move || d.manage(inspect.clone(), Action::Inspect),
                )),
        )
        .child(when(
            move || is_full.get(),
            move || caption(move || trf!("code.noRoom", max = AGENTS_MAX)),
        ))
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
            if !r.checkout.is_empty() && !gone.get() {
                body = body.child(mono(r.checkout));
            }
            let (base, diff) = rebased.get().unwrap_or((r.base, r.diff));
            if !base.is_empty() {
                let short: String = base.chars().take(12).collect();
                body = body.child(mono(short));
            }
            if !diff.is_empty() {
                body = body.child(section("code.changes", mono(diff)));
            }
            body.into_element()
        }))
}
