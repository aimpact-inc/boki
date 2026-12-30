//! What reviews say about a version, and asking for them.

use nsh_core::prelude::*;

use super::rebase::short;
use super::work::{printed, worth_words};
use super::{Desk, controls};
use crate::managed::{REVIEWER, Work, WorkAction};
use crate::tasks::{
    By, Evidence, Fact, Finding, Missing, Opinion, ROUNDS_MAX, Relation, Seat, Step, TaskState,
    Worth,
};
use crate::trf;
use crate::ui::{
    StatusLook, caption, copy_btn, inner_row, label, label_strong, mono, open_btn, primary_btn,
    quiet_btn, row, row_open, row_state, rows, say, section_with, tr, when_at,
};

/// Of one finding, and of all together, in the words that go with a version that is sent back. Its
/// makers get the findings themselves, too.
const PROBLEM_MAX: usize = 200;
const REASON_MAX: usize = 4_000;

/// None: it is not about a review, or the list of reviewers says it.
pub(super) fn missing(missing: &Missing) -> Option<SharedString> {
    Some(match missing {
        Missing::Blocking(fix) => trf!(
            "work.missingBlocking",
            problem = fix.finding.problem,
            advice = fix.finding.advice
        ),
        Missing::ReviewerModelUnknown => tr("work.missingReviewerModel"),
        Missing::Reviews { needed, have, .. } => {
            trf!("work.missingReviews", have = have, needed = needed)
        }
        _ => return None,
    })
}

pub(super) fn worth(worth: Worth) -> &'static str {
    match worth {
        Worth::CoverageUnknown => "work.worthCoverageUnknown",
        Worth::NotIndependent => "work.worthNotIndependent",
        Worth::NotOtherModel => "work.worthNotOtherModel",
        Worth::SameReviewer => "work.worthSameReviewer",
        Worth::NotCarried => "work.worthNotCarried",
        Worth::HandedOver => "work.worthHandedOver",
        _ => "work.worthNoAnswer",
    }
}

fn name(reviewer: &str) -> SharedString {
    match reviewer.strip_prefix(REVIEWER) {
        Some(number) => trf!("work.reviewer", number = number),
        None => reviewer.to_owned().into(),
    }
}

fn result(opinion: &Opinion) -> &'static str {
    match opinion {
        Opinion::Passes { remarks } if remarks.is_empty() => "work.passed",
        Opinion::Passes { .. } => "work.passedRemarks",
        Opinion::Blocks { .. } => "work.blocks",
        Opinion::Ended => "work.worthNoAnswer",
    }
}

/// Of each reviewer of the current version the last seat.
fn seats(work: &Work) -> Vec<Seat> {
    let Some(candidate) = &work.verdict.candidate else {
        return vec![];
    };
    let rounds = work.basis.record.rounds();
    let mut all: Vec<Seat> = vec![];
    for seat in rounds
        .filter(|round| round.candidate == candidate.id)
        .flat_map(|round| &round.seats)
    {
        match all.iter_mut().find(|it| it.reviewer == seat.reviewer) {
            Some(before) => *before = seat.clone(),
            None => all.push(seat.clone()),
        }
    }
    all
}

/// The last thing that is known about a seat, with its id.
fn answer<'a>(work: &'a Work, seat: &str) -> Option<(&'a str, &'a Evidence, &'a Opinion)> {
    let all = work.basis.record.evidence();
    let all = all.filter_map(|(id, it)| match &it.fact {
        Fact::Review {
            review, opinion, ..
        } if review == seat => Some((id, it, opinion)),
        _ => None,
    });
    all.last()
}

/// The answers about the version before that this one was given with its new base.
fn carried(work: &Work) -> Vec<(&str, &Evidence)> {
    let version = work.verdict.candidate.as_ref();
    let ids = version.map_or(&[][..], |it| it.carried());
    let all = work.basis.record.evidence();
    all.filter(|(id, _)| ids.iter().any(|it| it == id))
        .collect()
}

/// The ids of what the list of reviewers shows.
pub(super) fn shown(work: &Work) -> Vec<&str> {
    let seats = seats(work);
    let all = seats.iter().filter_map(|seat| answer(work, &seat.id));
    let carried = carried(work).into_iter().map(|(id, _)| id);
    all.map(|(id, ..)| id).chain(carried).collect()
}

pub(super) fn is_open(work: &Work) -> bool {
    let mut missing = work.verdict.missing.iter();
    work.reviewing.is_some() || missing.any(|it| matches!(it, Missing::OpenReview(_)))
}

/// Who reads this version, what they said, and the button to ask or why nobody can be asked.
pub(super) fn panel(d: Desk, work: &Work) -> Option<impl IntoElement> {
    let verdict = &work.verdict;
    let can_ask = verdict.steps.contains(&Step::AskReview);
    let (seats, carried) = (seats(work), carried(work));
    let nobody = seats.is_empty() && carried.is_empty();
    let implementer_unknown = verdict.missing.contains(&Missing::ImplementerModelUnknown);
    let reviewer_unknown = verdict.missing.contains(&Missing::ReviewerModelUnknown);
    let hopeless = implementer_unknown || reviewer_unknown;
    if !can_ask && !hopeless && nobody && work.reviewing.is_none() {
        return None;
    }
    let task = work.basis.task.clone();
    let mut action = controls();
    if is_open(work) {
        action = action.child(quiet_btn(
            "task-reviews-stop",
            move || tr("work.stopReviews"),
            d.pending,
            move || d.act(&task, WorkAction::StopReviews),
        ));
    } else if let Some(version) = verdict
        .candidate
        .clone()
        .filter(|_| can_ask && task.state == TaskState::Todo)
    {
        action = action.child(primary_btn(
            "task-reviews-ask",
            move || tr("work.askReviews"),
            d.pending,
            move || {
                let candidate = version.id.clone();
                d.act(&task, WorkAction::AskReviews { candidate })
            },
        ));
    }

    let mut body = view().app_class("gap-2");
    if let Some(round) = verdict.round {
        body = body.child(caption(move || {
            trf!("work.reviewsRound", round = round, max = ROUNDS_MAX)
        }));
    }
    if implementer_unknown {
        body = body.child(label(move || tr("work.missingImplementerModel")));
    }
    if let Some(candidate) = &verdict.candidate {
        let mut shown = std::collections::BTreeSet::new();
        for by in work.basis.record.implementers(&candidate.id) {
            if let By::Agent(agent) = by
                && let Some(model) = agent.model.clone()
                && shown.insert(model.clone())
            {
                body = body.child(caption(move || {
                    trf!("work.implementedWith", model = model.clone())
                }));
            }
        }
    }
    if can_ask {
        let profiles = work.basis.rules.get().map(|rules| &rules.review_profiles);
        if let Some(profiles) = profiles.filter(|profiles| !profiles.is_empty()) {
            let profiles = crate::managed::reviewers(&work.basis.record, verdict)
                .iter()
                .filter_map(|(index, _)| profiles.get(*index))
                .map(|profile| profile.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            body = body.child(caption(move || {
                trf!("work.reviewsSentToProfiles", profiles = profiles.clone())
            }));
        } else {
            body = body.child(caption(move || tr("work.reviewsSent")));
        }
    }
    let here = verdict.candidate.as_ref().map(|it| &it.id);
    let elsewhere = work.reviewing.as_ref();
    if elsewhere.is_some_and(|it| Some(&it.candidate) != here) {
        body = body.child(caption(move || tr("work.reviewsOther")));
    }
    if verdict.stage == crate::tasks::Stage::Blocked {
        body = body.child(label(move || tr("work.reviewsLast")));
    }
    if !nobody {
        let carried = carried.iter();
        let carried = carried.map(|(id, evidence)| line(d, work, id, evidence).into_element());
        let lines = seats.iter().map(|seat| match answer(work, &seat.id) {
            Some((id, evidence, _)) => line(d, work, id, evidence).into_element(),
            None if let Some(unkept) = work.unkept_reviews.iter().find(|it| it.seat == seat.id) => {
                unkept_line(d, work, seat, &unkept.why).into_element()
            }
            None => {
                let (look, words) = waits(work, seat);
                let line = row().child(row_state(name(&seat.reviewer), move || look, words));
                line.into_element()
            }
        });
        body = body.child(rows().children(carried.chain(lines).collect::<Vec<_>>()));
    }
    Some(section_with("work.reviews", action, body))
}

fn waits(work: &Work, seat: &Seat) -> (StatusLook, SharedString) {
    match work
        .reviewing
        .as_ref()
        .and_then(|now| now.reading.get(&seat.id))
    {
        Some(since) => {
            let since = when_at(*since);
            (StatusLook::BUSY, trf!("work.reviewReads", time = since))
        }
        _ if work.seats_held.contains(&seat.id) => (StatusLook::QUIET, tr("work.reviewWaits")),
        _ => (StatusLook::ATTENTION, tr("work.reviewLost")),
    }
}

/// One answer, and all of it when it is open.
pub(super) fn line(d: Desk, work: &Work, id: &str, evidence: &Evidence) -> impl IntoElement {
    let judged = work.verdict.evidence.iter().find(|it| it.evidence == id);
    let worth = judged.map_or(Worth::NoAnswer, |it| it.worth);
    let relation = judged.and_then(|it| it.relation);
    let (reviewer, opinion) = match &evidence.fact {
        Fact::Review {
            review, opinion, ..
        } => {
            let mut rounds = work.basis.record.rounds();
            let seat = rounds.find_map(|it| it.seats.iter().find(|seat| seat.id == *review));
            (seat.map(|seat| name(&seat.reviewer)), opinion.clone())
        }
        _ => (None, Opinion::Ended),
    };
    let reviewer = reviewer.unwrap_or_else(|| match &evidence.by {
        By::Agent(agent) => name(&agent.id),
        By::User => tr("work.you"),
        By::Boki => tr("code.boki"),
    });
    let reviewer = match &evidence.by {
        By::Agent(agent) if agent.model.is_some() => format!(
            "{} · {}",
            reviewer,
            agent.model.as_deref().unwrap_or_default()
        )
        .into(),
        _ => reviewer,
    };
    let counts = worth == Worth::Counts;
    let look = match &opinion {
        Opinion::Passes { .. } if counts => StatusLook::GOOD,
        Opinion::Blocks { .. } if counts => StatusLook::ATTENTION,
        Opinion::Ended if worth == Worth::NoAnswer => StatusLook::ATTENTION,
        _ => StatusLook::QUIET,
    };
    let mut words = vec![tr(result(&opinion)), when_at(evidence.at)];
    if !matches!(worth, Worth::Counts | Worth::NoAnswer) {
        words.push(tr(worth_words(worth)));
    }
    // Of the version that the reviewer has seen, when it is not this one.
    let mut before = carried(work).into_iter().filter(|(its, _)| *its == id);
    let before = before.next().and_then(|(_, it)| {
        let mut known = work.basis.record.candidates();
        Some(short(&known.find(|known| known.id == it.candidate)?.commit))
    });
    if counts && before.is_some() {
        words.push(tr("rebase.carriedShort"));
    }
    let words: Vec<_> = words.iter().map(SharedString::as_str).collect();
    let said = (look, words.join(" · ").into());
    let inside = whole(
        d,
        evidence.clone(),
        opinion,
        relation,
        before.filter(|_| counts),
    );
    opens(d, work, id, reviewer, said, inside)
}

/// Its answer is there and counts for nothing, because the record didn't take it.
fn unkept_line(d: Desk, work: &Work, seat: &Seat, why: &str) -> impl IntoElement {
    let words = trf!("work.unkeptReview", why = say(why));
    let said = (StatusLook::ATTENTION, words);
    let inside = view().app_class("py-2").child(everything(d));
    opens(d, work, &seat.id, name(&seat.reviewer), said, inside)
}

/// The row of a reviewer that opens on what is `inside`.
fn opens(
    d: Desk,
    work: &Work,
    id: &str,
    reviewer: SharedString,
    (look, words): (StatusLook, SharedString),
    inside: impl IntoElement,
) -> impl IntoElement {
    let of = id.to_owned();
    let open = computed(move || {
        let opened = d.opened;
        opened.with(|it| it.as_ref().is_some_and(|(open, _)| *open == of))
    });
    let (task, id) = (work.basis.task.id.clone(), id.to_owned());
    let who = reviewer.clone();
    let line = row()
        .child(row_state(reviewer, move || look, words))
        .child(open_btn(
            "review-open",
            move || tr("work.answer"),
            move || trf!("work.answerOf", reviewer = who),
            open,
            move |open| d.open_output(&task, open.then(|| id.clone())),
        ));
    row_open("review", open, line, inside)
}

fn everything(d: Desk) -> impl IntoElement {
    view()
        .app_class("gap-1")
        .child(label_strong(move || tr("work.answerWhole")))
        .child(printed(d, "work.answerNone"))
}

fn finding(kind: &'static str, finding: Finding) -> impl IntoElement {
    let advice = finding.advice;
    view()
        .test_id("review-finding")
        .app_class("gap-1")
        .child(caption(move || tr(kind)))
        .child(label(finding.problem))
        .child(mono(finding.evidence))
        .child(label(move || trf!("work.findingAdvice", advice = advice)))
}

fn whole(
    d: Desk,
    evidence: Evidence,
    opinion: Opinion,
    relation: Option<Relation>,
    before: Option<String>,
) -> impl IntoElement {
    let path = evidence.artifact;
    let (kind, findings) = match opinion {
        Opinion::Passes { remarks } => ("work.findingRemark", remarks),
        Opinion::Blocks { findings } => ("work.findingBlocks", findings),
        Opinion::Ended => ("work.findingRemark", vec![]),
    };
    let findings = findings.into_iter().map(|it| finding(kind, it));
    let mut about = view()
        .app_class("gap-1")
        .child(caption(say(&evidence.covers)));
    for limit in evidence.limits.lines() {
        about = about.child(caption(say(limit)));
    }
    if let Some(before) = before {
        about = about.child(caption(move || trf!("rebase.carried", commit = before)));
    }
    if relation == Some(Relation::Unknown) {
        about = about.child(caption(move || tr("work.reviewModel")));
    }
    view()
        .app_class("gap-4 py-2")
        .children(findings.collect::<Vec<_>>())
        .child(about)
        .child(everything(d))
        .child(
            inner_row().child(copy_btn("review-copy-path", "work.copyPath", move || {
                Some(path.clone().into())
            })),
        )
}

/// What the user is offered to say with a version that is sent back.
pub(super) fn reason(work: &Work) -> SharedString {
    let mut reason = String::new();
    for missing in &work.verdict.missing {
        if let Missing::Blocking(fix) = missing {
            let problem = fix.finding.problem.lines().next().unwrap_or_default();
            let line: String = problem.chars().take(PROBLEM_MAX).collect();
            if reason.chars().count() + line.chars().count() > REASON_MAX {
                break;
            }
            reason.push_str(&format!("- {line}\n"));
        }
    }
    reason.into()
}
