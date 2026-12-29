//! What a piece of work still needs before the user can accept it, and what may be done next. It is
//! worked out from the facts at hand and from nothing else, and no one else works it out: a screen
//! shows it, and [`super::EvidenceStore`] refuses what it does not allow.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::evidence::{
    Agent, By, Candidate, Entry, Evidence, Fact, Finding, Opinion, Outcome, Record, Repository,
    Room, Round, Seat, digest,
};
use super::{Task, TaskState};

/// Review rounds that one line of fixes gets.
pub const ROUNDS_MAX: u8 = 2;

/// What a project asks of this change. The Host has already chosen between the rules for ordinary
/// and for risky parts of the project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    /// The only checks that prove anything. None at all is a gap, not a pass.
    pub checks: Vec<CheckRule>,
    /// None: the project does not say.
    pub reviews: Option<Reviews>,
    /// How long a pass is good for. None: for as long as nothing else changes.
    pub valid_ms: Option<u64>,
    /// Rules of the project that nobody could decide for this change.
    pub unclear: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRule {
    pub check: String,
    /// The fingerprint of what the check runs, and how.
    pub definition: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reviews {
    /// Each by a reviewer of its own, who did not work on the change.
    Needed {
        count: u8,
        /// Each also by a model of its own, which is known and which no implementer used.
        other_model: bool,
    },
    Waived {
        /// Why this change needs none.
        ground: String,
    },
}

impl Policy {
    /// It is kept with reviews and acceptances, so it is spelled out: neither the order of the rules
    /// nor a field of a later Boki changes it. How long a pass is good for is no part of it.
    pub fn fingerprint(&self) -> String {
        fn sorted<T: Ord>(items: impl Iterator<Item = T>) -> Vec<T> {
            items.collect::<BTreeSet<_>>().into_iter().collect()
        }
        let checks = self
            .checks
            .iter()
            .map(|rule| (&rule.check, &rule.definition));
        let reviews = match &self.reviews {
            None => ("unsaid", 0, false, ""),
            Some(Reviews::Needed { count, other_model }) => ("needed", *count, *other_model, ""),
            Some(Reviews::Waived { ground }) => ("waived", 0, false, ground.trim()),
        };
        digest(&(
            "policy-1",
            sorted(checks),
            reviews,
            sorted(self.unclear.iter()),
        ))
    }

    /// The number of reviews, and whether by other models. None: the project does not say.
    pub(super) fn reviews(&self) -> Option<(u8, bool)> {
        match self.reviews.as_ref()? {
            Reviews::Needed { count: 0, .. } => None,
            Reviews::Needed { count, other_model } => Some((*count, *other_model)),
            Reviews::Waived { ground } => (!ground.trim().is_empty()).then_some((0, false)),
        }
    }
}

/// What the Host has read and checked just now.
#[derive(Clone, Debug)]
pub struct Facts {
    pub task: Task,
    /// None: the project has none.
    pub policy: Option<Policy>,
    /// What the project is bound to.
    pub repository: Repository,
    /// The commit that the task's target is at, read where the delivery will write. None: it could
    /// not be read, or the task has no target. Work that was delivered needs no verdict any more:
    /// once others build on it, this would call the target moved.
    pub tip: Option<String>,
    pub now: u64,
}

impl Facts {
    /// The digest of what is reviewed and accepted. The title is no part of it. Kept for good, so it
    /// is spelled out.
    pub(super) fn brief(&self) -> String {
        let brief = &self.task.brief;
        digest(&("brief-1", &brief.goal, &brief.criteria, &brief.delivery))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub stage: Stage,
    /// Empty only when everything that the project asks for is there.
    pub missing: Vec<Missing>,
    /// Whatever is not here is refused.
    pub steps: Vec<Step>,
    /// All evidence of the task, the oldest first, and what each piece is worth now.
    pub evidence: Vec<Judged>,
    /// The version that is being judged. None while there is work to do.
    pub candidate: Option<Candidate>,
    /// 1, and one more each time the work was sent back.
    pub attempt: u32,
    /// The review round of the candidate.
    pub round: Option<u8>,
    /// The last time the user accepted something.
    pub accepted: Option<Accepted>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// There is no version to judge, or it was sent back.
    Working,
    Verifying,
    InReview,
    ToAccept,
    /// Accepted, and still to be delivered. The record of the delivery tells when it is done.
    ToDeliver,
    /// The last round of reviews found something that has to change. This is for good.
    Blocked,
    /// Accepted, and it goes nowhere. Only the user can undo it, by asking for something else.
    Finished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    /// Part of the record needs a newer Boki. It may hold a failure.
    NewerBoki,
    /// Boki keeps no more about this task. Start another one.
    RecordFull,
    NoCandidate,
    NoPolicy,
    Unclear(String),
    /// The policy names no check.
    NoChecks,
    /// The policy does not say how many reviews, or why none.
    NoReviewRule,
    OtherRepository,
    /// The task now goes to another target than this version was made for.
    OtherTarget,
    TargetUnknown,
    /// The work has to be put on the new commit, as a new version.
    TargetMoved {
        to: String,
    },
    Check {
        check: String,
        why: CheckGap,
    },
    /// A reviewer has not answered yet.
    OpenReview(Seat),
    /// Another model has to review it, and it is not known which one an implementer used. No review
    /// can ever count.
    ImplementerModelUnknown,
    /// It has to change, whatever other reviewers say. It can also be about a version before.
    Blocking {
        /// The evidence that says so.
        evidence: String,
        finding: Finding,
    },
    Reviews {
        needed: u8,
        have: u8,
        other_model: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckGap {
    NotRun,
    Failed {
        evidence: String,
    },
    Unfinished {
        evidence: String,
    },
    /// There is a result, but it proves nothing.
    NotCounted {
        evidence: String,
        worth: Worth,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Put up a version to be judged, also in place of the present one.
    Submit,
    RunChecks,
    AskReview,
    SendBack,
    Accept,
    Deliver,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judged {
    pub evidence: String,
    pub worth: Worth,
    /// Only of a reviewer's answer, also when it counts. Nothing but [`Relation::OtherModel`] is a
    /// review by another model.
    pub relation: Option<Relation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Worth {
    /// It counts, for or against.
    Counts,
    /// A person can look at it. It proves nothing.
    ToLookAt,
    OtherCandidate,
    /// The version it is about sits on another commit, target or repository than now.
    OtherBase,
    OtherDefinition,
    OtherPolicy,
    /// The goal, the conditions or the target of the task were others.
    OtherBrief,
    Expired,
    /// A newer run of the same check took its place.
    Replaced,
    /// Someone says that the check passed. Boki did not run it.
    OnlySaid,
    /// The policy does not name this check, or there is no policy.
    NotTrusted,
    /// The reviewer worked on the change.
    NotIndependent,
    /// The policy wants another model, and this one is the same or not known.
    NotOtherModel,
    /// This reviewer counts already. Where the policy wants other models, so does its model.
    SameReviewer,
    /// The review ended without an answer.
    NoAnswer,
}

/// How a reviewer stands to everyone who worked on the change, the closest one first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Relation {
    Implementer,
    SameModel,
    /// A model is not known, so it may be the same one.
    Unknown,
    /// Its model is known, and no implementer used it.
    OtherModel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accepted {
    /// The press that did it. A delivery names it.
    pub request: String,
    pub candidate: String,
    pub at: u64,
    /// Why the user has to accept again. None: it holds.
    pub lapsed: Option<Lapse>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lapse {
    /// It was sent back, or another version was put up since.
    OtherCandidate,
    /// The goal, the conditions or the target of the task are others now.
    OtherBrief,
    /// The version is not for the commit, target or repository of now.
    OtherBase,
    OtherPolicy,
}

impl Verdict {
    pub fn allows(&self, step: Step) -> bool {
        self.steps.contains(&step)
    }
}

impl Missing {
    fn is_review(&self) -> bool {
        matches!(
            self,
            Self::OpenReview(_)
                | Self::Blocking { .. }
                | Self::Reviews { .. }
                | Self::ImplementerModelUnknown
        )
    }
}

impl Relation {
    pub fn of(reviewer: &Agent, implementers: &[&By]) -> Self {
        let to = |by: &&By| match by {
            // Another name does not make it someone else.
            By::Agent(agent) if agent.id == reviewer.id || agent.run == reviewer.run => {
                Self::Implementer
            }
            By::Agent(Agent { model: None, .. }) => Self::Unknown,
            _ if reviewer.model.is_none() => Self::Unknown,
            By::Agent(agent) if agent.model == reviewer.model => Self::SameModel,
            _ => Self::OtherModel,
        };
        implementers.iter().map(to).min().unwrap_or(Self::Unknown)
    }

    fn counts(self, other_model: bool) -> bool {
        match self {
            Self::Implementer => false,
            Self::SameModel | Self::Unknown => !other_model,
            Self::OtherModel => true,
        }
    }
}

/// What a round asks for. Only a round that asked for the same can stand in for reading it again.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Asks<'a> {
    pub count: u8,
    pub other_model: bool,
    pub brief: &'a str,
}

impl<'a> Asks<'a> {
    fn of(round: &'a Round) -> Self {
        Self {
            count: round.count,
            other_model: round.other_model,
            brief: &round.brief,
        }
    }
}

/// The reviews of a task. All of it is worked out anew each time from what was said about which
/// version, so that it makes no difference when an answer arrives.
pub(super) struct Rounds<'a> {
    record: &'a Record,
    /// Each candidate with the number of its round, in the order in which they were put up.
    numbers: Vec<(&'a str, u8)>,
    /// The number of a candidate that would be put up now.
    next: u8,
    /// The findings that nobody has sent back since they came in.
    waiting: Vec<(&'a str, &'a Evidence)>,
}

impl<'a> Rounds<'a> {
    pub fn of(record: &'a Record) -> Self {
        let mut rounds = Self {
            record,
            numbers: vec![],
            next: 1,
            waiting: vec![],
        };
        let findings: Vec<_> = record
            .evidence()
            .filter(|(_, evidence)| evidence.blocks())
            .collect();
        // Where the present attempt begins in `numbers`.
        let mut attempt = 0;
        for filed in &record.entries {
            match &filed.entry {
                Entry::Candidate(candidate) => {
                    if rounds.numbers.len() > attempt {
                        rounds.next = rounds.after_last();
                    }
                    rounds.numbers.push((&candidate.id, rounds.next));
                }
                Entry::Evidence(evidence) if evidence.blocks() => {
                    rounds.waiting.push((&filed.request, evidence));
                }
                // The fix is for what is sent back now, and for what is still to come about the
                // same versions.
                Entry::SentBack { .. } => {
                    let ours = &rounds.numbers[attempt..];
                    let about = |id: &str| ours.iter().any(|(ours, _)| *ours == id);
                    let late = findings.iter().filter(|(_, e)| about(&e.candidate));
                    let found = rounds.waiting.iter().chain(late);
                    let worst = found.map(|(_, e)| rounds.number(&e.candidate)).max();
                    rounds.next = match worst {
                        Some(number) => ROUNDS_MAX.min(number + 1),
                        None => rounds.after_last(),
                    };
                    rounds.waiting.clear();
                    attempt = rounds.numbers.len();
                }
                _ => {}
            }
        }
        rounds
    }

    /// A round that everybody passed ends the count, so that a target which moves later does not use
    /// it up. One that was cut short keeps it.
    fn after_last(&self) -> u8 {
        match self.numbers.last() {
            Some((id, number)) if !self.passed(id) => *number,
            _ => 1,
        }
    }

    pub fn number(&self, candidate: &str) -> u8 {
        let its = self.numbers.iter().filter(|(id, _)| *id == candidate);
        its.map(|(_, number)| *number).max().unwrap_or(self.next)
    }

    /// What has to change before anything goes on. A finding of the last round stays for good.
    fn blocking(&self) -> impl Iterator<Item = (&'a str, &'a Evidence)> {
        self.record.evidence().filter(|(id, evidence)| {
            let waits = self.waiting.iter().any(|(waiting, _)| waiting == id);
            evidence.blocks() && (waits || self.is_last(evidence))
        })
    }

    fn is_last(&self, evidence: &Evidence) -> bool {
        self.number(&evidence.candidate) >= ROUNDS_MAX
    }

    /// The seats that have no answer yet.
    pub fn open(&self, candidate: &str) -> Vec<&'a Seat> {
        let rounds = self.record.rounds().filter(|r| r.candidate == candidate);
        let answered = |seat: &&Seat| {
            self.record
                .evidence()
                .any(|(_, e)| matches!(&e.fact, Fact::Review { review, .. } if *review == seat.id))
        };
        rounds
            .flat_map(|round| &round.seats)
            .filter(|seat| !answered(seat))
            .collect()
    }

    /// As many independent reviewers as asked for have answered, and no one is left.
    fn complete(&self, candidate: &str, asks: Asks, rounds: &[&Round]) -> bool {
        let implementers = self.record.implementers(candidate);
        let mut independent = vec![];
        for (_, evidence) in self.record.evidence() {
            if let Fact::Review { review, opinion } = &evidence.fact
                && let By::Agent(agent) = &evidence.by
                && *opinion != Opinion::Ended
                && rounds
                    .iter()
                    .any(|r| r.seats.iter().any(|s| s.id == *review))
                && Relation::of(agent, &implementers).counts(asks.other_model)
            {
                add(&mut independent, agent, asks.other_model);
            }
        }
        independent.len() >= usize::from(asks.count) && self.open(candidate).is_empty()
    }

    fn passed(&self, candidate: &str) -> bool {
        let mut findings = self.record.evidence().filter(|(_, e)| e.blocks());
        let rounds: Vec<_> = self
            .record
            .rounds()
            .filter(|round| round.candidate == candidate)
            .collect();
        rounds.last().is_some_and(|last| {
            self.complete(candidate, Asks::of(last), &rounds)
                && !findings.any(|(_, evidence)| evidence.candidate == candidate)
        })
    }

    /// All of `candidate` has been read in the way that is asked for, by the first `until` rounds.
    fn is_read(&self, candidate: &str, asks: Asks, until: usize) -> bool {
        let rounds = self.record.rounds().take(until).enumerate();
        let same: Vec<_> = rounds
            .filter(|(_, round)| round.candidate == candidate && Asks::of(round) == asks)
            .collect();
        // Each `since` was there before its round, so this ends.
        let whole = same.iter().all(|(at, round)| {
            let since = round.since.as_ref();
            since.is_none_or(|since| self.is_read(since, asks, *at))
        });
        let same: Vec<_> = same.into_iter().map(|(_, round)| round).collect();
        whole && !same.is_empty() && self.complete(candidate, asks, &same)
    }

    /// The version that a review of `candidate` can start from: only what changed since then, and
    /// what that touches, has to be read. None: all of it.
    pub fn since(&self, candidate: &str, asks: Asks) -> Option<String> {
        if self.number(candidate) == 1 {
            return None;
        }
        let mut before = self.numbers.iter().rev().map(|(id, _)| *id);
        before
            .find(|id| *id != candidate && self.is_read(id, asks, usize::MAX))
            .map(ToOwned::to_owned)
    }
}

/// Whether it is one more reviewer, and not one of these under another name. With `other_model` it
/// also needs a model that none of them has.
fn add<'a>(reviewers: &mut Vec<&'a Agent>, reviewer: &'a Agent, other_model: bool) -> bool {
    let new = !reviewers.iter().any(|known| {
        known.id == reviewer.id
            || known.run == reviewer.run
            || (other_model && known.model == reviewer.model)
    });
    if new {
        reviewers.push(reviewer);
    }
    new
}

struct Case<'a> {
    record: &'a Record,
    facts: &'a Facts,
    current: Option<&'a Candidate>,
    rounds: &'a Rounds<'a>,
    /// What is wrong with the target of the current candidate.
    target: Option<Missing>,
}

impl<'a> Case<'a> {
    /// The current candidate is not for where the work goes now.
    fn moved(&self) -> bool {
        self.target
            .as_ref()
            .is_some_and(|gap| *gap != Missing::TargetUnknown)
    }

    fn expired(&self, evidence: &Evidence) -> bool {
        let valid = self
            .facts
            .policy
            .as_ref()
            .and_then(|policy| policy.valid_ms);
        valid.is_some_and(|valid| self.facts.now.saturating_sub(evidence.at) > valid)
    }

    /// `counted` are the reviewers whose pass counts already.
    fn worth(&self, id: &str, evidence: &'a Evidence, counted: &mut Vec<&'a Agent>) -> Worth {
        // What has to change stays so, whatever became of the target, the policy or the time.
        if self.rounds.blocking().any(|(blocking, _)| blocking == id) {
            return Worth::Counts;
        }
        let Some(current) = self.current.filter(|c| c.id == evidence.candidate) else {
            let base = |candidate: &Candidate| candidate.base.clone();
            let its = self.record.known(&evidence.candidate).map(base);
            let now = self.record.candidates().next_back().map(base);
            return if its == now {
                Worth::OtherCandidate
            } else {
                Worth::OtherBase
            };
        };
        if self.moved() {
            return Worth::OtherBase;
        }
        match &evidence.fact {
            Fact::Screenshot => Worth::ToLookAt,
            Fact::Check {
                check,
                definition,
                outcome,
            } => self.check_worth(id, evidence, (check, definition), *outcome),
            Fact::Review {
                opinion: Opinion::Ended,
                ..
            } => Worth::NoAnswer,
            Fact::Review { review, .. } => {
                let Some(policy) = &self.facts.policy else {
                    return Worth::NotTrusted;
                };
                let round = self.record.seat(review).map(|(round, _)| round);
                if round.is_none_or(|round| round.policy != policy.fingerprint()) {
                    return Worth::OtherPolicy;
                }
                if round.is_none_or(|round| round.brief != self.facts.brief()) {
                    return Worth::OtherBrief;
                }
                if self.expired(evidence) {
                    return Worth::Expired;
                }
                let By::Agent(reviewer) = &evidence.by else {
                    return Worth::NotIndependent;
                };
                let relation = Relation::of(reviewer, &self.record.implementers(&current.id));
                let other_model = policy.reviews().is_some_and(|(_, other)| other);
                if relation == Relation::Implementer {
                    return Worth::NotIndependent;
                }
                if !relation.counts(other_model) {
                    return Worth::NotOtherModel;
                }
                if add(counted, reviewer, other_model) {
                    Worth::Counts
                } else {
                    Worth::SameReviewer
                }
            }
        }
    }

    fn check_worth(
        &self,
        id: &str,
        evidence: &Evidence,
        (check, definition): (&str, &str),
        outcome: Outcome,
    ) -> Worth {
        let rules = self.facts.policy.iter().flat_map(|policy| &policy.checks);
        let mut rules = rules.filter(|rule| rule.check == check).peekable();
        if evidence.by != By::Boki {
            return Worth::OnlySaid;
        }
        if rules.peek().is_none() {
            return Worth::NotTrusted;
        }
        if !rules.any(|rule| rule.definition == definition) {
            return Worth::OtherDefinition;
        }
        // The one that was reported last, because a clock can be set back.
        let last = self.record.evidence().filter(|(_, other)| {
            other.candidate == evidence.candidate
                && other.by == By::Boki
                && matches!(&other.fact, Fact::Check { check: its, definition: defined, .. }
                    if its == check && defined == definition)
        });
        if last.last().map(|(last, _)| last) != Some(id) {
            Worth::Replaced
        } else if outcome == Outcome::Passed && self.expired(evidence) {
            Worth::Expired
        } else {
            Worth::Counts
        }
    }

    fn check_gap(&self, rule: &CheckRule, judged: &[Judged]) -> Option<CheckGap> {
        // One of another version is no news about this one.
        let current = &self.current?.id;
        let results = self.record.evidence().zip(judged);
        let results = results.filter(|((_, evidence), _)| evidence.candidate == *current);
        let mut results = results.filter_map(|((id, evidence), judged)| match &evidence.fact {
            Fact::Check {
                check,
                definition,
                outcome,
            } if *check == rule.check => Some((id.to_owned(), definition, *outcome, judged.worth)),
            _ => None,
        });
        let mut other = CheckGap::NotRun;
        results
            .find_map(|(evidence, definition, outcome, worth)| {
                if worth != Worth::Counts {
                    if worth != Worth::Replaced {
                        other = CheckGap::NotCounted { evidence, worth };
                    }
                    return None;
                }
                if *definition != rule.definition {
                    return None;
                }
                Some(match outcome {
                    Outcome::Passed => None,
                    Outcome::Unfinished => Some(CheckGap::Unfinished { evidence }),
                    Outcome::Failed => Some(CheckGap::Failed { evidence }),
                })
            })
            .unwrap_or(Some(other))
    }
}

fn target_gap(candidate: &Candidate, facts: &Facts) -> Option<Missing> {
    if candidate.repository != facts.repository.normal() {
        return Some(Missing::OtherRepository);
    }
    if candidate.target != facts.task.brief.delivery {
        return Some(Missing::OtherTarget);
    }
    candidate.target.as_ref()?;
    match &facts.tip {
        None => Some(Missing::TargetUnknown),
        // At the candidate itself: it was delivered.
        Some(tip) if *tip == candidate.base || *tip == candidate.commit => None,
        Some(tip) => Some(Missing::TargetMoved { to: tip.clone() }),
    }
}

fn relation(record: &Record, evidence: &Evidence) -> Option<Relation> {
    match (&evidence.fact, &evidence.by) {
        (
            Fact::Review {
                opinion: Opinion::Passes { .. } | Opinion::Blocks { .. },
                ..
            },
            By::Agent(reviewer),
        ) => {
            let implementers = record.implementers(&evidence.candidate);
            Some(Relation::of(reviewer, &implementers))
        }
        _ => None,
    }
}

/// Whether the last thing that the user accepted is still what it was.
fn accepted(record: &Record, case: &Case) -> Option<Accepted> {
    let (at, filed, accepted) = record.accepted()?;
    let facts = case.facts;
    let since = &record.entries[at..];
    let replaced = since
        .iter()
        .any(|filed| matches!(filed.entry, Entry::Candidate(_) | Entry::SentBack { .. }));
    // Work that goes nowhere is done with, whatever becomes of the project.
    let goes_on = case.current.is_some_and(|now| now.target.is_some());
    let policy = facts.policy.as_ref().map(Policy::fingerprint);
    let lapsed = if replaced {
        Some(Lapse::OtherCandidate)
    } else if accepted.brief != facts.brief() {
        Some(Lapse::OtherBrief)
    } else if goes_on && case.moved() {
        Some(Lapse::OtherBase)
    } else if goes_on && policy.is_some_and(|policy| policy != accepted.policy) {
        Some(Lapse::OtherPolicy)
    } else {
        None
    };
    Some(Accepted {
        request: filed.request.clone(),
        candidate: accepted.candidate.clone(),
        at: filed.at,
        lapsed,
    })
}

pub fn decide(record: &Record, facts: &Facts) -> Verdict {
    let current = record.candidate();
    let rounds = Rounds::of(record);
    let case = Case {
        record,
        facts,
        current,
        rounds: &rounds,
        target: current.and_then(|candidate| target_gap(candidate, facts)),
    };
    let mut reviewers = vec![];
    let evidence: Vec<_> = record
        .evidence()
        .map(|(id, evidence)| Judged {
            evidence: id.to_owned(),
            worth: case.worth(id, evidence, &mut reviewers),
            relation: relation(record, evidence),
        })
        .collect();
    let have = u8::try_from(reviewers.len()).unwrap_or(u8::MAX);
    let accepted = accepted(record, &case);
    let holds = accepted.as_ref().is_some_and(|it| it.lapsed.is_none());
    let finished = holds && current.is_some_and(|candidate| candidate.target.is_none());
    let blocking = !finished && rounds.blocking().next().is_some();
    let blocked = blocking && rounds.blocking().any(|(_, e)| rounds.is_last(e));

    let mut missing = vec![];
    let mut steps = vec![];
    if !record.newer.is_empty() {
        missing.push(Missing::NewerBoki);
    }
    let findings = rounds.blocking().flat_map(|(id, evidence)| {
        let findings = evidence.findings().iter();
        findings.map(|finding| Missing::Blocking {
            evidence: id.to_owned(),
            finding: finding.clone(),
        })
    });
    if current.is_none() {
        missing.push(Missing::NoCandidate);
        missing.extend(findings);
        if !blocked {
            steps.push(Step::Submit);
        }
    } else if let Some(current) = current.filter(|_| !finished) {
        missing.extend(case.target.clone());
        let mut needed = None;
        if let Some(policy) = &facts.policy {
            missing.extend(policy.unclear.iter().cloned().map(Missing::Unclear));
            if policy.checks.is_empty() {
                missing.push(Missing::NoChecks);
            }
            needed = policy.reviews();
            if needed.is_none() {
                missing.push(Missing::NoReviewRule);
            }
            missing.extend(policy.checks.iter().filter_map(|rule| {
                case.check_gap(rule, &evidence).map(|why| Missing::Check {
                    check: rule.check.clone(),
                    why,
                })
            }));
        } else {
            missing.push(Missing::NoPolicy);
        }
        let checks = missing.iter().any(|m| matches!(m, Missing::Check { .. }));
        let verified = missing.is_empty();
        missing.extend(findings);
        let open = rounds.open(&current.id);
        let asked = usize::from(have) + open.len();
        missing.extend(open.into_iter().cloned().map(Missing::OpenReview));
        let (needed, other_model) = needed.unwrap_or_default();
        let implementers = record.implementers(&current.id);
        let hopeless = other_model
            && implementers
                .iter()
                .any(|by| matches!(by, By::Agent(Agent { model: None, .. })));
        if hopeless {
            missing.push(Missing::ImplementerModelUnknown);
        }
        if have < needed {
            missing.push(Missing::Reviews {
                needed,
                have,
                other_model,
            });
        }
        if !blocked {
            steps.push(Step::SendBack);
        }
        if !blocking {
            steps.push(Step::Submit);
            if checks && !case.moved() {
                steps.push(Step::RunChecks);
            }
            if verified && !hopeless && asked < usize::from(needed) {
                steps.push(Step::AskReview);
            }
            if missing.is_empty() && !holds {
                steps.push(Step::Accept);
            }
            let there = facts.tip.as_ref() == Some(&current.commit);
            if missing.is_empty() && holds && !there {
                steps.push(Step::Deliver);
            }
        }
    }
    let complete = missing.is_empty();
    // A delivery adds nothing here, so what was accepted in time can still go out, as long as there
    // is room for a failure to stop it.
    if record.room() == Room::ForFailures {
        steps.retain(|step| *step == Step::Deliver);
    }
    if !record.newer.is_empty()
        || record.room() == Room::None
        || matches!(facts.task.state, TaskState::Paused | TaskState::Cancelled)
    {
        steps.clear();
    }
    if !finished && record.room() != Room::ForAll && !steps.contains(&Step::Deliver) {
        missing.push(Missing::RecordFull);
    }

    let stage = if finished {
        Stage::Finished
    } else if blocked {
        Stage::Blocked
    } else if current.is_none() {
        Stage::Working
    } else if holds && !blocking {
        Stage::ToDeliver
    } else if complete {
        Stage::ToAccept
    } else if missing.iter().all(Missing::is_review) {
        Stage::InReview
    } else {
        Stage::Verifying
    };
    Verdict {
        stage,
        missing,
        steps,
        evidence,
        round: current
            .filter(|now| record.rounds().any(|round| round.candidate == now.id))
            .map(|now| rounds.number(&now.id)),
        candidate: current.cloned(),
        attempt: record.attempt(),
        accepted,
    }
}
