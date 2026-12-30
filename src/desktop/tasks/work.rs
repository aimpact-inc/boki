//! What the work on a task is worth now: its stage, what is missing, the checks, and only the
//! steps that the verdict allows. Reviews and the delivery have files of their own.

use nsh_core::prelude::*;

use super::{Desk, automatic, controls, delivery, pull, rebase, review};
use crate::managed::{Work, WorkAction};
use crate::tasks::{
    By, CheckGap, Evidence, Fact, Missing, Outcome, Stage, Step, StoredRules, Task, TaskState,
    Worth,
};
use crate::trf;
use crate::ui::{
    StatusLook, caption, copy_btn, form_field, held_dialog, inner_row, label, mono, open_btn,
    primary_btn, quiet_btn, row, row_open, row_state, rows, say, section, section_with, text_area,
    tr, when_at,
};

/// Of what no longer counts, the newest.
const OLD_MAX: usize = 20;

pub(super) fn stage(stage: Stage) -> &'static str {
    match stage {
        Stage::Working => "work.stageWorking",
        Stage::Verifying => "work.stageVerifying",
        Stage::InReview => "work.stageInReview",
        Stage::ToAccept => "work.stageToAccept",
        Stage::ToDeliver => "work.stageToDeliver",
        Stage::Blocked => "work.stageBlocked",
        Stage::Finished => "work.stageFinished",
    }
}

pub(super) fn outcome(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Passed => "work.passed",
        Outcome::Unfinished => "work.unfinished",
        Outcome::Failed => "work.failed",
    }
}

pub(super) fn worth_words(worth: Worth) -> &'static str {
    match worth {
        Worth::Counts => "work.worthCounts",
        Worth::ToLookAt => "work.worthToLookAt",
        Worth::OtherCandidate => "work.worthOtherCandidate",
        Worth::OtherBase => "work.worthOtherBase",
        Worth::OtherDefinition => "work.worthOtherDefinition",
        Worth::OtherPolicy => "work.worthOtherPolicy",
        Worth::OtherBrief => "work.worthOtherBrief",
        Worth::Expired => "work.worthExpired",
        Worth::Replaced => "work.worthReplaced",
        Worth::OnlySaid => "work.worthOnlySaid",
        Worth::NotTrusted => "work.worthNotTrusted",
        Worth::NotIndependent
        | Worth::NotOtherModel
        | Worth::SameReviewer
        | Worth::NoAnswer
        | Worth::CoverageUnknown
        | Worth::NotCarried
        | Worth::HandedOver => review::worth(worth),
    }
}

/// Why it is missing, in words. None: the stage or the list of checks says it.
fn missing(missing: &Missing) -> Option<SharedString> {
    Some(match missing {
        Missing::Check { .. } | Missing::NoCandidate => return None,
        Missing::OtherBoki => tr("work.missingOtherBoki"),
        Missing::RecordFull => tr("work.missingRecordFull"),
        Missing::NoPolicy => tr("work.missingNoPolicy"),
        Missing::NoChecks => tr("work.missingNoChecks"),
        Missing::NoReviewRule => tr("work.missingNoReviewRule"),
        Missing::Unclear(what) => trf!("work.missingUnclear", what = what),
        Missing::OtherRepository
        | Missing::OtherTarget
        | Missing::TargetUnknown
        | Missing::TargetMoved { .. } => delivery::missing(missing)?,
        Missing::OpenReview(_)
        | Missing::ImplementerModelUnknown
        | Missing::ReviewerModelUnknown
        | Missing::Blocking(_)
        | Missing::Reviews { .. } => review::missing(missing)?,
    })
}

/// Everything below the goal of the task, but its run.
pub(super) fn panel(d: Desk, task: Task) -> impl IntoElement {
    let id = task.id.clone();
    view()
        .test_id("task-work")
        .app_class("gap-5")
        .child(dynamic(move || {
            let Some(work) = d.work.get() else {
                return view().into_element();
            };
            let mut all = view().app_class("gap-5").child(judged(d, &work));
            if let Some(automatic) = automatic::section_of(d, &work) {
                all = all.child(automatic);
            }
            if let Some(checks) = checks(d, &work) {
                all = all.child(checks);
            }
            if let Some(reviews) = review::panel(d, &work) {
                all = all.child(reviews);
            }
            if let Some(old) = old(d, &work) {
                all = all.child(old);
            }
            all.into_element()
        }))
        .child(send_back(d, id.clone()))
        .child(pull::dialog(d, id))
}

fn judged(d: Desk, work: &Work) -> impl IntoElement {
    let verdict = &work.verdict;
    let project = work.basis.project.clone();
    let on_new_base = rebase::facts(work);
    let missing = verdict.missing.iter().filter_map(|it| {
        if on_new_base.is_some() && matches!(it, Missing::TargetMoved { .. }) {
            return None;
        }
        let words = match (it, &work.basis.rules) {
            (Missing::NoPolicy, StoredRules::Newer) => tr("work.missingNewerRules"),
            _ => missing(it)?,
        };
        let line = row().child(row_state(
            words,
            || StatusLook::QUIET,
            SharedString::default(),
        ));
        let rules = matches!(
            it,
            Missing::NoPolicy | Missing::NoChecks | Missing::NoReviewRule
        ) && work.basis.rules != StoredRules::Newer;
        let project = project.clone();
        Some(if rules {
            line.child(quiet_btn(
                "task-rules",
                move || tr("rules.open"),
                d.pending,
                move || d.rules_of(project.clone()),
            ))
        } else {
            line
        })
    });
    let missing: Vec<_> = missing.collect();
    let mut body = view().app_class("gap-2");
    if let Some(version) = &verdict.candidate {
        let short = rebase::short(&version.commit);
        let attempt = verdict.attempt;
        body = body.child(caption(move || {
            trf!("work.version", commit = short, attempt = attempt)
        }));
        if let Some(origin) = rebase::origin(work) {
            body = body.child(origin);
        }
        for limit in version.limits.lines() {
            body = body.child(caption(say(limit)));
        }
    }
    body = body.child(super::pictures::attachments(d, work));
    if let Some(why) = &work.checks_refused {
        body = body.child(caption(trf!("work.checksRefused", why = say(why))));
    }
    if let Some(why) = &work.unkept {
        body = body.child(caption(trf!("work.unkept", why = say(why))));
    }
    if let Some(moved) = on_new_base {
        body = body.child(view().test_id("task-new-base").child(rows().child(moved)));
    }
    if !missing.is_empty() {
        body = body.child(rows().children(missing));
    }
    if let Some(facts) = delivery::facts(d, work) {
        body = body.child(facts);
    }
    if let Some(facts) = pull::facts(d, work) {
        body = body.child(facts);
    }
    let stage = if work.basis.record.unread.is_empty() {
        delivery::stage(work).unwrap_or(stage(verdict.stage))
    } else {
        // What the rest of the record comes to is not known.
        "code.otherBoki"
    };
    section_with(stage, actions(d, work), body)
}

/// Whether the button for it has something to do.
fn can_check(work: &Work) -> bool {
    let mut missing = work.verdict.missing.iter();
    work.verdict.steps.contains(&Step::RunChecks)
        && missing.any(|it| matches!(it, Missing::Check { .. }))
}

fn actions(d: Desk, work: &Work) -> impl IntoElement {
    let mut all = controls();
    let has_checks = work.checking.is_some() || work.checks_wait.is_some();
    if work.basis.task.state != TaskState::Todo && !has_checks {
        return all;
    }
    let task = work.basis.task.clone();
    if has_checks {
        all = all.child(quiet_btn(
            "task-checks-stop",
            move || tr("work.stopChecks"),
            d.pending,
            move || d.act(&task, WorkAction::StopChecks),
        ));
    } else if let Some(version) = verdict_candidate(work).filter(|_| can_check(work)) {
        all = all.child(primary_btn(
            "task-checks-run",
            move || tr("work.runChecks"),
            d.pending,
            move || {
                let candidate = version.clone();
                d.act(&task, WorkAction::RunChecks { candidate })
            },
        ));
    }
    if work.basis.task.state != TaskState::Todo {
        return all;
    }
    if let Some(rebase) = rebase::action(d, work) {
        all = all.child(rebase);
    }
    if let Some(delivery) = delivery::actions(d, work) {
        all = all.child(delivery);
    }
    if let Some(pull) = pull::action(d, work) {
        all = all.child(pull);
    }
    if work.verdict.steps.contains(&Step::SendBack) {
        all = all.child(quiet_btn(
            "task-send-back",
            move || tr("work.sendBack"),
            d.pending,
            move || d.open_back(),
        ));
    }
    all
}

fn verdict_candidate(work: &Work) -> Option<String> {
    work.verdict.candidate.as_ref().map(|it| it.id.clone())
}

/// It names what the user saw when it was opened, whatever has come in since.
fn send_back(d: Desk, task: String) -> impl IntoElement {
    held_dialog(
        "send-back",
        move || tr("work.sendBackTitle"),
        move || d.back.with(Option::is_some),
        move || d.back.set(None),
        ("send-back-confirm", move || tr("work.sendBackDo")),
        d.pending,
        move || {
            let Some(work) = d.back.get_untracked().filter(|it| it.basis.task.id == task) else {
                return;
            };
            let (Some(candidate), Ok(request)) = (verdict_candidate(&work), super::new_id("back"))
            else {
                return;
            };
            let action = WorkAction::SendBack {
                request,
                candidate,
                reason: d.own_reason(),
                seen: work.seen(),
            };
            d.act(&work.basis.task, action);
        },
        view()
            .app_class("gap-4")
            .child(caption(move || tr("work.sendBackKeeps")))
            .child(form_field(
                "work.reason",
                text_area(
                    "send-back-reason",
                    "work.reason",
                    "work.reasonHint",
                    d.reason,
                ),
            )),
    )
}

/// How a check of the project stands for this version.
fn check_state(work: &Work, name: &str) -> (StatusLook, SharedString) {
    let candidate = work.verdict.candidate.as_ref();
    if let Some(now) = &work.checking
        && now.check == name
        && candidate.is_some_and(|it| it.id == now.candidate)
    {
        let since = when_at(now.since);
        return (StatusLook::BUSY, trf!("work.runs", time = since));
    }
    let gap = work.verdict.missing.iter().find_map(|it| match it {
        Missing::Check { check, why } if check == name => Some(why),
        _ => None,
    });
    match gap {
        Some(CheckGap::NotRun) => (StatusLook::QUIET, tr("work.notRun")),
        Some(CheckGap::Failed { .. }) => (StatusLook::ATTENTION, tr("work.failed")),
        Some(CheckGap::Unfinished { .. }) => (StatusLook::ATTENTION, tr("work.unfinished")),
        Some(CheckGap::NotCounted { worth: it, .. }) => {
            (StatusLook::ATTENTION, tr(worth_words(*it)))
        }
        // Not named as missing is not enough to call it passed.
        None => {
            let judged = |id: &str| work.verdict.evidence.iter().find(|it| it.evidence == id);
            let result = last(work, name).and_then(|(id, it)| Some((judged(id)?.worth, &it.fact)));
            match result {
                Some((Worth::Counts, Fact::Check { outcome: it, .. })) => {
                    let look = if *it == Outcome::Passed {
                        StatusLook::GOOD
                    } else {
                        StatusLook::ATTENTION
                    };
                    (look, tr(outcome(*it)))
                }
                Some((it, _)) => (StatusLook::ATTENTION, tr(worth_words(it))),
                None => (StatusLook::QUIET, tr("work.notRun")),
            }
        }
    }
}

fn is_check(evidence: &Evidence, name: &str) -> bool {
    matches!(&evidence.fact, Fact::Check { check, .. } if check == name)
}

/// The last result of a check for the version that is being judged.
fn last<'a>(work: &'a Work, name: &str) -> Option<(&'a str, &'a Evidence)> {
    let candidate = work.verdict.candidate.as_ref()?;
    let all = work.basis.record.evidence();
    all.filter(|(_, it)| it.candidate == candidate.id && it.by == By::Boki && is_check(it, name))
        .last()
}

fn checks(d: Desk, work: &Work) -> Option<impl IntoElement> {
    work.verdict.candidate.as_ref()?;
    let rules = work
        .basis
        .rules
        .get()
        .cloned()
        .filter(|it| !it.checks.is_empty())?;
    let project = work.basis.project.clone();
    let lines = rules.checks.iter().map(|check| {
        let (look, mut words) = check_state(work, &check.name);
        let last = last(work, &check.name).map(|(id, it)| (id.to_owned(), it.clone()));
        let Some((id, evidence)) = last else {
            let line = row().child(row_state(check.name.clone(), move || look, words));
            return line.into_element();
        };
        if !look.spins {
            words = format!("{words} · {}", when_at(evidence.at)).into();
        }
        let name = check.name.clone();
        let task = work.basis.task.id.clone();
        let of = id.clone();
        let open = computed(move || {
            d.opened
                .with(|it| it.as_ref().is_some_and(|(open, _)| *open == of))
        });
        let line = row()
            .child(row_state(check.name.clone(), move || look, words))
            .child(open_btn(
                "check-open",
                move || tr("work.output"),
                move || trf!("work.outputOf", check = name),
                open,
                move |open| d.open_output(&task, open.then(|| id.clone())),
            ));
        row_open("check", open, line, output(d, evidence)).into_element()
    });
    Some(section_with(
        "code.checks",
        quiet_btn(
            "task-rules-change",
            move || tr("rules.open"),
            d.pending,
            move || d.rules_of(project.clone()),
        ),
        rows().children(lines.collect::<Vec<_>>()),
    ))
}

/// What ran, what is special about it, and the end of what it printed.
fn output(d: Desk, evidence: Evidence) -> impl IntoElement {
    let path = evidence.artifact;
    let mut all = view().app_class("gap-2 py-2").child(mono(evidence.covers));
    for limit in evidence.limits.lines() {
        all = all.child(label(say(limit)));
    }
    all.child(printed(d, "work.noOutput"))
        .child(
            inner_row().child(copy_btn("check-copy-path", "work.copyPath", move || {
                Some(path.clone().into())
            })),
        )
}

/// What was read for the result that is open. `nothing` is for an empty one.
pub(super) fn printed(d: Desk, nothing: &'static str) -> impl IntoElement {
    dynamic(move || {
        let printed = d
            .opened
            .with(|it| it.as_ref().and_then(|(_, it)| it.clone()));
        match printed {
            None => caption(move || tr("work.reading")).into_element(),
            Some(Err(error)) => caption(error).into_element(),
            Some(Ok(printed)) if printed.is_empty() => caption(move || tr(nothing)).into_element(),
            Some(Ok(printed)) => mono(printed).into_element(),
        }
    })
}

/// What there was and doesn't count now, with the reason.
fn old(d: Desk, work: &Work) -> Option<impl IntoElement> {
    let all: std::collections::BTreeMap<_, _> = work.basis.record.evidence().collect();
    let rules = work
        .basis
        .rules
        .get()
        .into_iter()
        .flat_map(|rules| &rules.checks);
    // The lists of checks and reviewers have these.
    let shown: Vec<_> = rules
        .filter_map(|it| Some(last(work, &it.name)?.0))
        .chain(review::shown(work))
        .collect();
    let lines = work.verdict.evidence.iter().rev().filter_map(|judged| {
        let evidence = all.get(judged.evidence.as_str())?;
        if judged.worth == Worth::Counts || shown.contains(&judged.evidence.as_str()) {
            return None;
        }
        let (title, result) = match &evidence.fact {
            Fact::Check {
                check, outcome: it, ..
            } => (check.clone().into(), tr(outcome(*it))),
            Fact::Review { .. } => {
                let line = review::line(d, work, &judged.evidence, evidence);
                return Some(line.into_element());
            }
            Fact::Screenshot if judged.worth == Worth::ToLookAt => return None,
            Fact::Screenshot => (tr("work.screenshot"), SharedString::default()),
        };
        let facts = [result, when_at(evidence.at), tr(worth_words(judged.worth))];
        let facts: Vec<_> = facts.iter().filter(|it| !it.is_empty()).collect();
        let facts = facts.iter().map(|it| it.as_str()).collect::<Vec<_>>();
        let look = || StatusLook::QUIET;
        let line = row().child(row_state(
            title,
            look,
            SharedString::from(facts.join(" · ")),
        ));
        Some(line.into_element())
    });
    let lines: Vec<_> = lines.take(OLD_MAX).collect();
    (!lines.is_empty()).then(|| section("work.old", rows().children(lines)))
}
