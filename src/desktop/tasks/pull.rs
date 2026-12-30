//! The pull request of a version: opening it, what GitHub says is in the way, and the merge there.
//! What may be done now is said by the Host alone, see [`PullWork`].

use nsh_core::prelude::*;

use super::Desk;
use super::delivery::{branch, line};
use crate::managed::{Failed, Pending, Pull, PullWork, Words, Work, WorkAction};
use crate::tasks::{Gap, Method, PullStatus, Step};
use crate::trf;
use crate::ui::{
    StatusLook, caption, confirm, copy_btn, form_field, held_dialog, primary_btn, quiet_btn, rows,
    text_area, text_input, tr, when_at,
};

/// What the user is about to publish.
#[derive(Clone, Copy)]
pub(super) struct Form {
    /// The version as it was when the dialog was opened.
    of: Signal<Option<Box<Work>>>,
    title: Signal<SharedString>,
    body: Signal<SharedString>,
}

impl Form {
    pub fn new() -> Self {
        Self {
            of: signal(None),
            title: super::field(),
            body: super::field(),
        }
    }

    /// The words stay, for another try.
    pub fn close(self) {
        self.of.set(None);
    }

    pub fn clear(self) {
        self.close();
        self.title.set(SharedString::default());
        self.body.set(SharedString::default());
    }

    fn open(self, work: &Work) {
        if self.title.with_untracked(|it| it.is_empty()) {
            let brief = &work.basis.task.brief;
            self.title.set(brief.title.clone().into());
            self.body.set(brief.goal.clone().into());
        }
        self.of.set(Some(Box::new(work.clone())));
    }

    fn words(self) -> Words {
        Words {
            title: self.title.get_untracked().to_string(),
            body: self.body.get_untracked().to_string(),
        }
    }
}

pub(super) fn is_busy(work: &Work) -> bool {
    work.pull.as_ref().is_some_and(|it| it.working)
}

fn is_of_version(work: &Work, pull: &Pull) -> bool {
    let version = work.verdict.candidate.as_ref();
    version.is_some_and(|it| it.commit == pull.commit)
}

fn is_open(pull: &Pull) -> bool {
    let seen = pull.seen.as_ref();
    seen.is_some_and(|it| it.status == PullStatus::Open)
}

fn send(d: Desk, work: &Work, number: Option<i32>, words: Words) {
    let Some(version) = &work.verdict.candidate else {
        return;
    };
    let action = WorkAction::OpenPull {
        candidate: version.id.clone(),
        shown: work.shown(),
        number,
        words,
    };
    d.act(&work.basis.task, action);
}

/// The solid button of the page once the version is accepted.
pub(super) fn action(d: Desk, work: &Work) -> Option<AnyElement> {
    let pull = work.pull.as_ref()?;
    if !work.verdict.steps.contains(&Step::Deliver) {
        return None;
    }
    let last = pull.last.as_ref();
    let work = work.clone();
    if pull.may_merge {
        let seen = last?.seen.clone()?;
        let word = match seen.method {
            Method::Merge => "pull.merge",
            Method::Squash => "pull.squash",
            Method::Rebase => "pull.rebase",
        };
        let name = seen.base.clone();
        let merge = move || {
            if let Some(version) = &work.verdict.candidate {
                let action = WorkAction::MergePull {
                    candidate: version.id.clone(),
                    shown: work.shown(),
                    number: seen.number,
                    method: seen.method,
                };
                d.act(&work.basis.task, action);
            }
        };
        let word = move || trf!(word, branch = name);
        return Some(primary_btn("task-pull-merge", word, d.pending, merge).into_element());
    }
    if !pull.may_open {
        return None;
    }
    // It keeps the words that it has on GitHub.
    let seen = last
        .filter(|it| is_open(it))
        .and_then(|it| it.seen.as_ref());
    if let Some(number) = seen
        .filter(|it| it.base == branch(&work))
        .map(|it| it.number)
    {
        let update = move || {
            let title = work.basis.task.brief.title.clone();
            let body = String::new();
            send(d, &work, Some(number), Words { title, body })
        };
        let word = move || tr("pull.update");
        return Some(primary_btn("task-pull-update", word, d.pending, update).into_element());
    }
    let word = move || tr("pull.open");
    let open = move || d.pull.open(&work);
    Some(primary_btn("task-pull-open", word, d.pending, open).into_element())
}

pub(super) fn dialog(d: Desk, task: String) -> impl IntoElement {
    let form = d.pull;
    let what = move || {
        form.of.with(|work| {
            let Some(work) = work else {
                return SharedString::default();
            };
            let binding = work.basis.project.binding.as_ref();
            let repository = binding.map_or("", |it| &it.full_name);
            trf!(
                "pull.publishes",
                repository = repository,
                branch = branch(work)
            )
        })
    };
    held_dialog(
        "pull-request",
        move || tr("pull.dialogTitle"),
        move || form.of.with(Option::is_some),
        move || form.close(),
        ("pull-request-confirm", move || tr("pull.do")),
        d.pending,
        move || {
            let work = form.of.get_untracked();
            if let Some(work) = work.filter(|it| it.basis.task.id == task) {
                send(d, &work, None, form.words());
            }
        },
        view()
            .app_class("gap-4")
            .child(caption(what))
            .child(form_field(
                "pull.title",
                text_input(
                    "pull-request-title",
                    "pull.title",
                    "pull.titleHint",
                    false,
                    form.title,
                ),
            ))
            .child(form_field(
                "pull.body",
                text_area("pull-request-body", "pull.body", "pull.bodyHint", form.body),
            )),
    )
}

/// Where the version stands on GitHub.
pub(super) fn facts(d: Desk, work: &Work) -> Option<impl IntoElement> {
    let pull = work.pull.as_ref()?;
    let lines = lines(work, pull);
    (!lines.is_empty()).then(|| {
        view()
            .test_id("task-pull-facts")
            .app_class("gap-3")
            .child(rows().children(lines))
            .children(looks(d, work, pull))
    })
}

fn lines(work: &Work, pull: &PullWork) -> Vec<AnyElement> {
    let warns = |title: SharedString, why: SharedString| {
        line(StatusLook::ATTENTION, title, why).into_element()
    };
    if pull.working {
        let line = line(StatusLook::BUSY, tr("pull.working"), tr("status.working"));
        return vec![line.into_element()];
    }
    if pull.unreadable {
        return vec![warns(tr("pull.unknown"), tr("deliver.unreadable"))];
    }
    let Some(last) = &pull.last else {
        return vec![];
    };
    let mut lines = vec![];
    match last.pending {
        Some(Pending::Merge { .. }) => {
            lines.push(warns(tr("pull.unknown"), tr("pull.unknownHint")));
        }
        Some(Pending::Open { .. }) => {
            lines.push(warns(tr("pull.unknownOpen"), tr("pull.unknownHint")));
        }
        None => {}
    }
    if let Some(failed) = last.failed {
        let (title, why) = match failed {
            Failed::NotPushed => ("pull.notPushed", "pull.notPushedHint"),
            Failed::NotOpened => ("pull.notOpened", "pull.notOpenedHint"),
            Failed::NotMerged => ("pull.notMerged", "pull.notMergedHint"),
        };
        lines.push(warns(tr(title), tr(why)));
    }
    if let Some(seen) = &last.seen {
        let named = |word: &str| trf!(word, number = seen.number, branch = seen.base);
        let at = trf!("pull.checkedAt", time = when_at(seen.at));
        let is_ours = seen.head == last.commit;
        let state = match seen.status {
            PullStatus::Open => line(StatusLook::QUIET, named("pull.number"), at),
            PullStatus::Merged if is_ours => line(
                StatusLook::GOOD,
                named("pull.merged"),
                tr("pull.mergedHint"),
            ),
            PullStatus::Merged => line(
                StatusLook::ATTENTION,
                named("pull.merged"),
                tr("pull.mergedOther"),
            ),
            PullStatus::Closed => line(StatusLook::ATTENTION, named("pull.closed"), at),
        };
        let url = format!("https://github.com/{}/pull/{}", last.full_name, seen.number);
        lines.push(
            state
                .child(copy_btn("task-pull-link", "pull.copyLink", move || {
                    Some(url.clone().into())
                }))
                .into_element(),
        );
        // What was in the way before an answer that never came says nothing now.
        if seen.status == PullStatus::Open && last.pending.is_none() {
            let is_older = !is_ours && last.placed.as_ref() == Some(&seen.head);
            if is_older || !is_of_version(work, last) {
                lines.push(warns(tr("pull.older"), tr("pull.olderHint")));
            } else if seen.gaps.is_empty() && seen.checks == 0 {
                lines.push(warns(tr("pull.noChecks"), tr("pull.noChecksHint")));
            } else if seen.gaps.is_empty() {
                let line = line(StatusLook::GOOD, tr("pull.clear"), tr("pull.clearHint"));
                lines.push(line.into_element());
            } else {
                lines.extend(seen.gaps.iter().map(|it| {
                    let (look, title, why) = gap(it);
                    line(look, title, why).into_element()
                }));
            }
        }
    }
    lines
}

/// Asks GitHub again, and the way out while nothing is known.
fn looks(d: Desk, work: &Work, pull: &PullWork) -> Option<impl IntoElement> {
    let last = pull.last.as_ref();
    let last = last.filter(|_| !pull.working && !pull.unreadable)?;
    let task = work.basis.task.clone();
    let check = quiet_btn(
        "task-pull-check",
        move || tr("pull.check"),
        d.pending,
        move || d.act(&task, WorkAction::CheckPull),
    );
    let mut all = super::controls().child(check);
    if last.pending.is_some() {
        let task = work.basis.task.clone();
        all = all.child(quiet_btn(
            "task-pull-give-up",
            move || tr("deliver.giveUp"),
            d.pending,
            move || {
                let task = task.clone();
                confirm(
                    tr("deliver.giveUpTitle"),
                    Some(tr("pull.giveUpText")),
                    tr("deliver.giveUpDo"),
                    move || d.act(&task, WorkAction::GiveUpPull),
                )
            },
        ));
    }
    Some(all)
}

/// What is in the way, and what helps.
fn gap(gap: &Gap) -> (StatusLook, SharedString, SharedString) {
    let warns = |title: SharedString, why: &str| (StatusLook::ATTENTION, title, tr(why));
    match gap {
        Gap::OtherHead => warns(tr("pull.otherHead"), "pull.otherHeadHint"),
        Gap::OtherBase => warns(tr("pull.otherBase"), "pull.otherBaseHint"),
        Gap::Draft => warns(tr("pull.draft"), "pull.draftHint"),
        Gap::Conflict => warns(tr("pull.conflict"), "pull.behindHint"),
        Gap::Behind => warns(tr("pull.behind"), "pull.behindHint"),
        Gap::ChecksFailed { names } => {
            let title = trf!("pull.checksFailed", names = names.join(", "));
            warns(title, "pull.checksFailedHint")
        }
        Gap::ChecksPending { names } => {
            let title = trf!("pull.checksPending", names = names.join(", "));
            (StatusLook::BUSY, title, tr("pull.checksPendingHint"))
        }
        Gap::ChangesRequested => warns(tr("pull.changesRequested"), "pull.onGitHub"),
        Gap::ReviewRequired => warns(tr("pull.reviewRequired"), "pull.onGitHub"),
        Gap::Unresolved { count } => {
            let title = trf!("pull.unresolved", count = count);
            warns(title, "pull.onGitHub")
        }
        Gap::NotAllowed => warns(tr("pull.notAllowed"), "pull.notAllowedHint"),
        Gap::Blocked => warns(tr("pull.blocked"), "pull.blockedHint"),
        Gap::Unknown => warns(tr("pull.unclear"), "pull.unclearHint"),
    }
}
