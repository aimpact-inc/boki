//! What Boki does by itself: the switch of a project, how often it may start an agent there, the
//! pause for all of them, and on the page of a task what comes next and why, or why nothing does.

use nsh_core::prelude::*;
use nsh_design::{toast_error, toast_info};

use super::{Desk, ask, project_name};
use crate::managed::advance::{
    AutoStep, Due, FIXES_MAX, Ground, Idle, Intent, Need, Next, TRIES_MAX, Waits,
};
use crate::managed::{AGENTS_MAX, Action, Phase, Work};
use crate::tasks::{
    Allowance, Consent, Fact, Project, ReviewProfile, STARTS_MAX, Shown, Starts, Switch, Task,
    TaskAction, TaskQuery, TaskState, TaskView,
};
use crate::trf;
use crate::ui::{
    StatusLook, caption, choice_input, form_field, inner_row, label, open_btn, panel, quiet_btn,
    row, row_open, row_state, row_text, rows, say, section, toggle, tr, when_at,
};

/// More projects than this are a number.
const NAMES_MAX: usize = 3;

impl Desk {
    /// It takes effect at once, and the page stays as it is, with what the user typed.
    fn switch(self, action: TaskAction) {
        self.command(action.clone(), move |revision| {
            self.board.update(|board| {
                let Some(board) = board else { return };
                match action {
                    TaskAction::Automatic { project, on, .. } => {
                        let on = on.is_some();
                        board.automatic.insert(project, Switch { on, revision });
                    }
                    TaskAction::TellChief { project, on, .. } => {
                        let on = on.is_some();
                        board.chief.insert(project, Switch { on, revision });
                    }
                    TaskAction::PauseAll { on, .. } => board.pause = Switch { on, revision },
                    TaskAction::AllowStarts { project, allow, .. } => {
                        let now = Allowance {
                            left: allow.as_ref().map_or(0, |it| it.count),
                            fixes: allow.as_ref().is_some_and(|it| it.fixes),
                            service: allow.map(|it| it.service),
                            revision,
                        };
                        board.starts.insert(project, now);
                    }
                    _ => {}
                }
            });
        });
    }

    fn command(self, action: TaskAction, done: impl FnOnce(u64) + 'static) {
        if self.pending.get_untracked() {
            return;
        }
        let Some(command) = super::command(action) else {
            return;
        };
        self.pending.set(true);
        self.failure.set(None);
        self.owner.run(|| {
            spawn(async move {
                let result = ask(|answer| self.store.task_command(command, answer)).await;
                match result {
                    Ok(receipt) => {
                        self.pending.set(false);
                        done(receipt.revision);
                    }
                    Err(error) => {
                        self.failure.set(Some(error));
                        self.look_at_switches().await;
                        self.pending.set(false);
                    }
                }
            })
        });
    }

    /// The page may be behind: that can be why it was refused.
    async fn look_at_switches(self) {
        let query = TaskQuery {
            limit: 1,
            ..TaskQuery::default()
        };
        if let Ok(now) = ask(|answer| self.store.tasks(query, answer)).await {
            self.board.update(|board| {
                if let Some(board) = board {
                    (board.automatic, board.pause) = (now.automatic, now.pause);
                    (board.starts, board.chief) = (now.starts, now.chief);
                }
            });
        }
    }
}

/// Whether Boki may start this task when its turn comes. None: there is nothing to start.
fn queued(d: Desk, task: &Task) -> Option<Switch> {
    let (now, may_run) = d.work.with(|work| {
        let work = work.as_ref()?;
        Some((work.automatic.queued, super::may_run(work)))
    })?;
    let is_held = d
        .run
        .with(|run| run.as_ref().is_some_and(|it| it.phase == Phase::Held));
    let can = task.state == TaskState::Todo && may_run && d.inspected.get() && !d.running();
    (now.on || can && !is_held).then_some(now)
}

/// Beside the button that starts the task at once.
pub(super) fn queue_button(d: Desk, task: Task) -> impl IntoElement {
    let of = task.clone();
    let now = computed(move || queued(d, &of));
    let word = move || {
        let is_on = now.get().is_some_and(|it| it.on);
        tr(if is_on { "queue.remove" } else { "queue.add" })
    };
    when(
        move || now.get().is_some(),
        move || {
            let task = task.clone();
            quiet_btn("task-queue", word, d.pending, move || {
                let Some(now) = now.get_untracked() else {
                    return;
                };
                let run = d
                    .run
                    .with_untracked(|run| run.as_ref().map(|it| it.generation));
                let project = d.work.with_untracked(|work| {
                    let work = work.as_ref();
                    work.map_or(0, |work| work.basis.project.revision)
                });
                let shown = Shown {
                    project,
                    task: task.revision,
                    run: run.unwrap_or(0),
                };
                let action = TaskAction::Queue {
                    task: task.id.clone(),
                    revision: now.revision,
                    on: (!now.on).then_some(shown),
                };
                let task = task.clone();
                d.command(action, move |_| d.manage(task, Action::Inspect));
            })
        },
    )
}

/// On the page that has no project data: what Boki begins by itself can be held back before it finds
/// GitHub and `hc` again.
pub(super) fn safe_pause(d: Desk) -> impl IntoElement {
    let held = signal(None::<Switch>);
    let busy = signal(false);
    let look = move || async move {
        if let Ok(pause) = ask(|answer| d.store.may_begin(answer)).await {
            held.set(pause);
        }
    };
    spawn(look());
    dynamic(move || {
        let Some(pause) = held.get() else {
            return view().into_element();
        };
        quiet_btn(
            "code-pause-all",
            move || tr("auto.pauseAllWork"),
            busy,
            move || {
                let pause = TaskAction::PauseAll {
                    revision: pause.revision,
                    on: true,
                };
                let Some(command) = super::command(pause) else {
                    return;
                };
                busy.set(true);
                spawn(async move {
                    let paused = ask(|answer| d.store.task_command(command, answer)).await;
                    busy.set(false);
                    match paused {
                        Ok(receipt) => {
                            // The board that comes back is the one from before.
                            d.board.update(|board| {
                                if let Some(board) = board {
                                    let revision = receipt.revision;
                                    board.pause = Switch { on: true, revision };
                                }
                            });
                            toast_info(tr("auto.paused"))
                        }
                        Err(error) => toast_error(error),
                    };
                    look().await;
                });
            },
        )
        .into_element()
    })
}

/// In the rules of a project: how often Boki may start an agent there, for what, and with which
/// service.
pub(super) fn starts(d: Desk, project: Project) -> impl IntoElement {
    let (id, revision) = (project.id, project.revision);
    let of = id.clone();
    let now = computed(move || {
        d.board
            .with(|board| board.as_ref()?.starts.get(&of).cloned())
    });
    let (service, count) = (super::field(), signal(SharedString::from("1")));
    let fixes = signal(false);
    let chosen = move || {
        let hash = service.get();
        d.store.read(|state| {
            let mut all = state.providers.iter();
            let it = all.find(|it| it.enabled && !hash.is_empty() && it.profile_hash == hash)?;
            Some(ReviewProfile {
                name: it.name.to_string(),
                hash: it.profile_hash.to_string(),
            })
        })
    };
    let is_open = computed(move || now.with(|it| it.as_ref().is_some_and(|it| it.left > 0)));
    let take_back = id.clone();
    section(
        "queue.title",
        panel("project-starts")
            .child(when(
                move || is_open.get(),
                move || {
                    let id = take_back.clone();
                    let words = move || {
                        let now = now.get().unwrap_or_default();
                        let name = now.service.map(|it| it.name).unwrap_or_default();
                        let words = if now.fixes { "fix.left" } else { "queue.left" };
                        trf!(words, count = now.left, service = name)
                    };
                    view()
                        .app_class("flex-row items-center justify-between gap-3")
                        .child(label(words))
                        .child(quiet_btn(
                            "project-starts-end",
                            move || tr("queue.end"),
                            d.pending,
                            move || {
                                d.switch(TaskAction::AllowStarts {
                                    project: id.clone(),
                                    revision: 0,
                                    allow: None,
                                });
                            },
                        ))
                },
            ))
            .child(when(
                move || !is_open.get(),
                move || {
                    let id = id.clone();
                    let counts = (1..=STARTS_MAX).map(|it| {
                        let words = trf!("queue.count", count = it);
                        (it.to_string().into(), words)
                    });
                    view()
                        .app_class("gap-3")
                        .child(form_field(
                            "queue.service",
                            dynamic(move || {
                                let mut all =
                                    vec![(SharedString::default(), tr("rules.chooseReviewer"))];
                                all.extend(super::rules::services(d));
                                choice_input(
                                    "project-starts-service",
                                    "queue.service",
                                    all,
                                    service,
                                )
                                .into_element()
                            }),
                        ))
                        .child(form_field(
                            "queue.howMany",
                            choice_input(
                                "project-starts-count",
                                "queue.howMany",
                                counts.collect(),
                                count,
                            ),
                        ))
                        .child(
                            view()
                                .app_class("flex-row items-center justify-between gap-3")
                                .child(label(move || tr("fix.switch")))
                                .child(toggle(
                                    "project-starts-fixes",
                                    "fix.switch",
                                    move || fixes.get(),
                                    d.pending,
                                    move |on| fixes.set(on),
                                )),
                        )
                        .child(super::controls().child(quiet_btn(
                            "project-starts-allow",
                            move || tr("queue.allow"),
                            move || d.pending.get() || now.get().is_none() || chosen().is_none(),
                            move || {
                                let count = count.get_untracked().parse().ok();
                                let seen = (now.get_untracked(), untracked(chosen), count);
                                if let (Some(now), Some(service), Some(count)) = seen {
                                    let with_fixes = fixes.get_untracked();
                                    // The next number is another decision.
                                    fixes.set(false);
                                    d.switch(TaskAction::AllowStarts {
                                        project: id.clone(),
                                        revision: now.revision,
                                        allow: Some(Starts {
                                            count,
                                            service,
                                            fixes: with_fixes,
                                            project: revision,
                                        }),
                                    });
                                }
                            },
                        )))
                },
            ))
            .child(caption(move || trf!("queue.consent", max = AGENTS_MAX)))
            .child(caption(move || trf!("fix.consent", max = FIXES_MAX))),
    )
}

/// In the rules of a project, apart from what is saved there. Nobody can agree to rules that are not
/// on the page yet.
pub(super) fn switch(d: Desk, project: Project) -> impl IntoElement {
    let (project, revision) = (project.id, project.revision);
    let of = project.clone();
    let shown = d.rules.revision;
    let now = computed(move || {
        d.board.with(|board| {
            let automatic = board.as_ref().map(|board| &board.automatic);
            automatic.and_then(|all| all.get(&of).copied())
        })
    });
    section(
        "auto.title",
        panel("project-automatic")
            .child(
                view()
                    .app_class("flex-row items-center justify-between gap-3")
                    .child(label(move || tr("auto.switch")))
                    .child(toggle(
                        "project-automatic-switch",
                        "auto.switch",
                        move || now.get().is_some_and(|it| it.on),
                        move || d.pending.get() || now.get().is_none() || shown.get().is_none(),
                        move |on| {
                            let seen = (now.get_untracked(), shown.get_untracked());
                            if let (Some(seen), Some(rules)) = seen {
                                let consent = Consent {
                                    project: revision,
                                    rules,
                                };
                                d.switch(TaskAction::Automatic {
                                    project: project.clone(),
                                    revision: seen.revision,
                                    on: on.then_some(consent),
                                });
                            }
                        },
                    )),
            )
            .child(label(move || tr("auto.consent")))
            .child(caption(move || trf!("auto.limits", max = TRIES_MAX))),
    )
}

/// In the rules of a project: whether whoever reports to the user hears how much waits there.
pub(super) fn chief(d: Desk, project: Project) -> impl IntoElement {
    let (project, shown) = (project.id, project.revision);
    let of = project.clone();
    let now = computed(move || {
        d.board
            .with(|board| board.as_ref()?.chief.get(&of).copied())
    });
    section(
        "chief.title",
        panel("project-chief")
            .child(
                view()
                    .app_class("flex-row items-center justify-between gap-3")
                    .child(label(move || tr("chief.switch")))
                    .child(toggle(
                        "project-chief-switch",
                        "chief.switch",
                        move || now.get().is_some_and(|it| it.on),
                        move || d.pending.get() || now.get().is_none(),
                        move |on| {
                            if let Some(seen) = now.get_untracked() {
                                d.switch(TaskAction::TellChief {
                                    project: project.clone(),
                                    revision: seen.revision,
                                    on: on.then_some(shown),
                                });
                            }
                        },
                    )),
            )
            .child(label(move || tr("chief.consent"))),
    )
}

fn is_on(board: &TaskView, project: &str) -> bool {
    board.automatic.get(project).is_some_and(|it| it.on)
}

/// Under the name of a project on the board.
pub(super) fn beside(board: &TaskView, project: &str, target: &str) -> SharedString {
    let mut words = vec![SharedString::from(target.to_owned())];
    if is_on(board, project) {
        words.push(tr("auto.projectOn"));
    }
    let left = board.starts.get(project).map_or(0, |it| it.left);
    if left > 0 {
        words.push(trf!("queue.may", count = left));
    }
    words.retain(|it| !it.is_empty());
    each(&words)
}

/// On the board, for as long as anything goes on by itself or is held back.
pub(super) fn pause(d: Desk) -> impl IntoElement {
    let state = computed(move || {
        d.board.with(|board| {
            let board = board.as_ref()?;
            let on = board.projects.iter().filter(|it| is_on(board, &it.id));
            let names: Vec<_> = on
                .map(|it| match &it.binding {
                    Some(binding) => binding.full_name.clone().into(),
                    None => project_name(it),
                })
                .collect();
            let left: u32 = board.starts.values().map(|it| it.left).sum();
            let is_on = left > 0 || !names.is_empty();
            (board.pause.on || is_on).then_some((board.pause, names, left))
        })
    });
    let is_paused = move || state.with(|it| it.as_ref().is_some_and(|(pause, ..)| pause.on));
    let title = move || {
        tr(if is_paused() {
            "auto.paused"
        } else {
            "auto.title"
        })
    };
    let detail = move || {
        if is_paused() {
            return tr("auto.pausedHint");
        }
        let Some((_, names, left)) = state.get() else {
            return SharedString::default();
        };
        let mut words = vec![];
        match names.len() {
            0 => {}
            1..=NAMES_MAX => words.push(trf!("auto.onIn", projects = names.join(", "))),
            count => words.push(trf!("auto.onCount", count = count)),
        }
        if left > 0 {
            words.push(trf!("queue.may", count = left));
        }
        each(&words)
    };
    when(
        move || state.with(Option::is_some),
        move || {
            rows().child(
                row()
                    .test_id("board-automatic")
                    .child(row_text(title, detail))
                    .child(quiet_btn(
                        "automatic-pause",
                        move || {
                            tr(if is_paused() {
                                "auto.resumeAll"
                            } else {
                                "auto.pauseAll"
                            })
                        },
                        d.pending,
                        move || {
                            if let Some((pause, ..)) = state.get_untracked() {
                                d.switch(TaskAction::PauseAll {
                                    revision: pause.revision,
                                    on: !pause.on,
                                });
                            }
                        },
                    )),
            )
        },
    )
}

fn ground(ground: Ground) -> SharedString {
    tr(match ground {
        Ground::NotRun => "auto.groundNotRun",
        Ground::Unfinished => "auto.groundUnfinished",
        Ground::OtherDefinition => "auto.groundOther",
        Ground::Queued => "queue.ground",
        Ground::Failed => "fix.ground",
    })
}

/// The same afterwards.
fn because(ground: Ground) -> SharedString {
    tr(match ground {
        Ground::NotRun => "auto.becauseNotRun",
        Ground::Unfinished => "auto.becauseUnfinished",
        Ground::OtherDefinition => "auto.becauseOther",
        Ground::Queued => "queue.because",
        Ground::Failed => "fix.because",
    })
}

fn attempt(step: &AutoStep, attempt: usize) -> SharedString {
    let max = match step {
        AutoStep::SendBack => FIXES_MAX,
        _ => TRIES_MAX,
    };
    trf!("auto.attempt", attempt = attempt, max = max)
}

fn step(step: &AutoStep) -> SharedString {
    match step {
        AutoStep::Check { check, .. } => check.clone().into(),
        AutoStep::AskReviews => tr("work.askReviews"),
        AutoStep::SendBack => tr("auto.sendBack"),
        AutoStep::Run => tr("code.startRun"),
    }
}

fn each(words: &[SharedString]) -> SharedString {
    words.join(" · ").into()
}

fn need(why: Need, of: Option<&AutoStep>) -> SharedString {
    let check = of.map(step).unwrap_or_default();
    match (why, of) {
        (Need::Stopped, Some(AutoStep::Run)) => tr("auto.needStoppedRun"),
        (Need::Stopped, _) => tr("auto.needStopped"),
        (Need::Tries, _) => trf!("auto.needTries", check = check, max = TRIES_MAX),
        (Need::Unkept, _) => trf!("auto.needUnkept", check = check),
        (Need::CostsModel, Some(AutoStep::AskReviews)) => tr("auto.needReviews"),
        (Need::CostsModel, Some(AutoStep::SendBack)) => tr("auto.needSendBack"),
        (Need::CostsModel, _) => tr("auto.needRun"),
        (Need::Starts, Some(AutoStep::SendBack)) => tr("fix.needStarts"),
        (Need::Starts, _) => tr("queue.needStarts"),
        (Need::Fixes, _) => trf!("fix.needFixes", max = FIXES_MAX),
        (Need::NoBetter, _) => tr("fix.needNoBetter"),
        (Need::Before, _) => tr("queue.needBefore"),
        (Need::Expired, _) => tr("auto.needExpired"),
        (Need::Rules, _) => tr("auto.needRules"),
        (Need::Target, _) => tr("auto.needTarget"),
        (Need::Accept, _) => tr("auto.needAccept"),
        (Need::Merge, _) => tr("auto.needMerge"),
        (Need::Blocked, _) => tr("auto.needBlocked"),
        (Need::OtherBoki, _) => tr("code.otherBoki"),
        (Need::RecordFull, _) => tr("work.missingRecordFull"),
        (Need::Look, _) => tr("auto.needLook"),
    }
}

fn idle(why: Idle, checks: bool) -> SharedString {
    tr(match why {
        Idle::Off => "auto.idleOff",
        Idle::AllPaused => "auto.idleAllPaused",
        Idle::TaskPaused => "auto.idleTaskPaused",
        Idle::Cancelled => "auto.idleCancelled",
        Idle::Running if !checks => "auto.idleRunningOnly",
        Idle::Running => "auto.idleRunning",
        Idle::Checking => "auto.idleChecking",
        Idle::Reviewing => "auto.idleReviewing",
        Idle::Merging => "auto.idleMerging",
        Idle::Done => "auto.idleDone",
    })
}

/// How it stands, and on what grounds.
fn state(work: &Work) -> (StatusLook, SharedString, SharedString) {
    match work.checks_wait {
        Some(Waits::Until(at)) => {
            let hint = trf!("auto.waitsUntilHint", time = when_at(at));
            return (StatusLook::QUIET, tr("auto.yoursLater"), hint);
        }
        Some(_) => return (StatusLook::QUIET, tr("auto.yours"), tr("auto.yoursHint")),
        None => {}
    }
    let facts = |due: &Due| [ground(due.ground), attempt(&due.step, due.attempt)];
    let until = |at: u64| {
        let again = trf!("auto.waitsUntilHint", time = when_at(at));
        match work.automatic.failed.as_deref() {
            Some(why) => format!("{}\n{again}", say(why)).into(),
            None => again,
        }
    };
    match &work.automatic.next {
        Next::Now(due) if due.step == AutoStep::Run => {
            (StatusLook::QUIET, tr("queue.next"), ground(due.ground))
        }
        Next::Now(due) if due.step == AutoStep::SendBack => {
            (StatusLook::QUIET, tr("fix.next"), each(&facts(due)))
        }
        Next::Waits(due, why) if due.step.starts_agent() => {
            let waits = match due.step {
                AutoStep::SendBack => "fix.waits",
                _ => "queue.queued",
            };
            let (title, hint) = match why {
                Waits::Tasks => (waits, tr("queue.waitsTasks")),
                Waits::Agent | Waits::Turn => (waits, tr("queue.waitsAgent")),
                Waits::Access => (waits, tr("queue.waitsAccess")),
                Waits::Until(at) => ("queue.waitsUntil", until(*at)),
            };
            (StatusLook::QUIET, tr(title), hint)
        }
        Next::Runs {
            step: now,
            attempt: at,
        } => {
            let begun = work.automatic.begun.iter().rev().find(|it| it.step == *now);
            let why = begun.map(|it| ground(it.ground));
            let words: Vec<_> = why.into_iter().chain([attempt(now, *at)]).collect();
            let title = trf!("auto.runs", check = step(now));
            (StatusLook::BUSY, title, each(&words))
        }
        Next::Now(due) => (
            StatusLook::QUIET,
            trf!("auto.next", check = step(&due.step)),
            each(&facts(due)),
        ),
        Next::Waits(due, why) => {
            let check = step(&due.step);
            let (title, hint) = match why {
                Waits::Turn | Waits::Agent | Waits::Tasks => {
                    (trf!("auto.waits", check = check), tr("auto.waitsHint"))
                }
                Waits::Access => (
                    trf!("auto.waitsAccess", check = check),
                    tr("auto.waitsAccessHint"),
                ),
                Waits::Until(at) => (trf!("auto.waitsUntil", check = check), until(*at)),
            };
            let [ground, attempt] = facts(due);
            (StatusLook::QUIET, title, each(&[hint, ground, attempt]))
        }
        Next::NeedsYou(of, why) => (
            StatusLook::ATTENTION,
            tr("auto.needsYou"),
            need(*why, of.as_ref()),
        ),
        Next::Nothing(why) => (
            StatusLook::QUIET,
            tr("auto.idle"),
            idle(*why, work.automatic.on),
        ),
    }
}

/// None: Boki does nothing by itself here, and never has.
pub(super) fn section_of(d: Desk, work: &Work) -> Option<impl IntoElement> {
    let automatic = &work.automatic;
    let is_quiet = !automatic.on && !automatic.queued.on;
    if is_quiet && automatic.begun.is_empty() && work.checks_wait.is_none() {
        return None;
    }
    let (look, title, detail) = state(work);
    let line = row().child(row_state(title, move || look, detail));
    let count = automatic.begun.len();
    let line = if count == 0 {
        line.into_element()
    } else {
        let steps = automatic.begun.iter().rev().map(|it| begun(work, it));
        let steps = view().children(steps.collect::<Vec<_>>());
        let open = computed(move || d.steps.get());
        let line = line.child(open_btn(
            "automatic-steps",
            move || trf!("auto.steps", count = count),
            move || trf!("auto.stepsOf", count = count),
            open,
            move |open| d.steps.set(open),
        ));
        row_open("automatic-line", open, line, steps).into_element()
    };
    let body = rows().test_id("task-automatic").child(line);
    Some(section("auto.title", body))
}

/// One thing that Boki did by itself, and what came of it.
fn begun(work: &Work, intent: &Intent) -> impl IntoElement {
    if intent.step == AutoStep::Run {
        // What came of it is on the page as a run and as a version.
        let facts = [because(intent.ground), when_at(intent.at)];
        return inner_row().child(row_text(step(&intent.step), each(&facts)));
    }
    let record = &work.basis.record;
    let versions = record.candidates();
    let mut versions = versions.filter(|it| Some(&it.id) == intent.candidate.as_ref());
    let version = versions.next().map(|it| {
        let short: String = it.commit.chars().take(10).collect();
        trf!("auto.version", commit = short)
    });
    if intent.step == AutoStep::SendBack {
        let mut facts = vec![because(intent.ground), when_at(intent.at)];
        facts.extend(version);
        return inner_row().child(row_text(step(&intent.step), each(&facts)));
    }
    let result = record.evidence().find(|(id, _)| *id == intent.request);
    let result = match result.map(|(_, it)| &it.fact) {
        Some(Fact::Check { outcome, .. }) => tr(super::work::outcome(*outcome)),
        _ if matches!(&work.automatic.next, Next::Runs { step, .. } if *step == intent.step) => {
            tr("status.working")
        }
        _ => tr("auto.noResult"),
    };
    let mut facts = vec![
        result,
        attempt(&intent.step, work.automatic.attempt(intent)),
        because(intent.ground),
    ];
    facts.push(when_at(intent.at));
    facts.extend(version);
    inner_row().child(row_text(step(&intent.step), each(&facts)))
}
