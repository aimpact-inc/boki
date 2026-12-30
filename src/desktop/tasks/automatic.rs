//! What Boki does by itself: the switch of a project, the pause for all of them, and on the page of
//! a task what comes next and why, or why nothing does.

use nsh_core::prelude::*;

use super::{Desk, ask, project_name};
use crate::managed::Work;
use crate::managed::advance::{AutoStep, Due, Ground, Idle, Intent, Need, Next, TRIES_MAX, Waits};
use crate::tasks::{Consent, Fact, Project, Switch, TaskAction, TaskQuery, TaskView};
use crate::trf;
use crate::ui::{
    StatusLook, caption, inner_row, label, open_btn, panel, quiet_btn, row, row_open, row_state,
    row_text, rows, section, toggle, tr, when_at,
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
                    TaskAction::PauseAll { on, .. } => board.pause = Switch { on, revision },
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
                    Ok(receipt) => done(receipt.revision),
                    Err(error) => {
                        self.failure.set(Some(error));
                        self.look_at_switches().await;
                    }
                }
                self.pending.set(false);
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
                }
            });
        }
    }
}

/// In the rules of a project, apart from what is saved there. Nobody can agree to rules that are not
/// on the page yet.
pub(super) fn switch(d: Desk, project: Project) -> impl IntoElement {
    let (project, revision) = (project.id, project.revision);
    let of = project.clone();
    let shown = computed(move || {
        let rules = d.rules;
        rules.revision.get().filter(|_| !rules.replaces.get())
    });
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

fn is_on(board: &TaskView, project: &str) -> bool {
    board.automatic.get(project).is_some_and(|it| it.on)
}

/// Under the name of a project on the board.
pub(super) fn beside(board: &TaskView, project: &str, target: &str) -> SharedString {
    if !is_on(board, project) {
        return target.to_owned().into();
    }
    let words = [target, &tr("auto.projectOn")];
    let words: Vec<_> = words.into_iter().filter(|it| !it.is_empty()).collect();
    words.join(" · ").into()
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
            (board.pause.on || !names.is_empty()).then_some((board.pause, names))
        })
    });
    let is_paused = move || state.with(|it| it.as_ref().is_some_and(|(pause, _)| pause.on));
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
        let names = state.get().map(|(_, names)| names).unwrap_or_default();
        match names.len() {
            0 => SharedString::default(),
            1..=NAMES_MAX => trf!("auto.onIn", projects = names.join(", ")),
            count => trf!("auto.onCount", count = count),
        }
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
                            if let Some((pause, _)) = state.get_untracked() {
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
    })
}

/// The same afterwards.
fn because(ground: Ground) -> SharedString {
    tr(match ground {
        Ground::NotRun => "auto.becauseNotRun",
        Ground::Unfinished => "auto.becauseUnfinished",
        Ground::OtherDefinition => "auto.becauseOther",
    })
}

fn attempt(attempt: usize) -> SharedString {
    trf!("auto.attempt", attempt = attempt, max = TRIES_MAX)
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

fn idle(why: Idle) -> SharedString {
    tr(match why {
        Idle::Off => "auto.idleOff",
        Idle::AllPaused => "auto.idleAllPaused",
        Idle::TaskPaused => "auto.idleTaskPaused",
        Idle::Cancelled => "auto.idleCancelled",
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
    let facts = |due: &Due| [ground(due.ground), attempt(due.attempt)];
    match &work.automatic.next {
        Next::Runs {
            step: now,
            attempt: at,
        } => {
            let begun = work.automatic.begun.iter().rev().find(|it| it.step == *now);
            let why = begun.map(|it| ground(it.ground));
            let words: Vec<_> = why.into_iter().chain([attempt(*at)]).collect();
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
                Waits::Turn => (trf!("auto.waits", check = check), tr("auto.waitsHint")),
                Waits::Access => (
                    trf!("auto.waitsAccess", check = check),
                    tr("auto.waitsAccessHint"),
                ),
                Waits::Until(at) => (
                    trf!("auto.waitsUntil", check = check),
                    trf!("auto.waitsUntilHint", time = when_at(*at)),
                ),
            };
            let [ground, attempt] = facts(due);
            (StatusLook::QUIET, title, each(&[hint, ground, attempt]))
        }
        Next::NeedsYou(of, why) => (
            StatusLook::ATTENTION,
            tr("auto.needsYou"),
            need(*why, of.as_ref()),
        ),
        Next::Nothing(why) => (StatusLook::QUIET, tr("auto.idle"), idle(*why)),
    }
}

/// None: Boki does nothing by itself here, and never has.
pub(super) fn section_of(d: Desk, work: &Work) -> Option<impl IntoElement> {
    let automatic = &work.automatic;
    if !automatic.on && automatic.begun.is_empty() && work.checks_wait.is_none() {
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
    let record = &work.basis.record;
    let result = record.evidence().find(|(id, _)| *id == intent.request);
    let result = match result.map(|(_, it)| &it.fact) {
        Some(Fact::Check { outcome, .. }) => tr(super::work::outcome(*outcome)),
        _ if matches!(&work.automatic.next, Next::Runs { step, .. } if *step == intent.step) => {
            tr("status.working")
        }
        _ => tr("auto.noResult"),
    };
    let versions = record.candidates();
    let mut versions = versions.filter(|it| Some(&it.id) == intent.candidate.as_ref());
    let version = versions.next().map(|it| {
        let short: String = it.commit.chars().take(10).collect();
        trf!("auto.version", commit = short)
    });
    let mut facts = vec![
        result,
        attempt(work.automatic.attempt(intent)),
        because(intent.ground),
    ];
    facts.push(when_at(intent.at));
    facts.extend(version);
    inner_row().child(row_text(step(&intent.step), each(&facts)))
}
