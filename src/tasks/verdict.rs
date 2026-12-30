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
    /// Whether a review still counts once Boki has put exactly the same change on a new base, which
    /// its reviewer has not seen.
    pub carry_reviews: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_profiles: Vec<super::ReviewProfile>,
    /// How long a pass is good for. None: for as long as nothing else changes.
    pub valid_ms: Option<u64>,
    #[serde(default)]
    pub incremental_review: bool,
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
    /// nor a field of a later Boki changes it. How long a pass is good for is no part of it, and
    /// neither is whether a review is carried over: both are asked anew each time.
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
        let policy = (
            "policy-1",
            sorted(checks),
            reviews,
            sorted(self.unclear.iter()),
        );
        if self.review_profiles.is_empty() {
            digest(&policy)
        } else {
            digest(&("review-profiles-1", policy, &self.review_profiles))
        }
    }

    /// An incremental review can only reuse coverage given under the same rules and lifetime.
    pub(crate) fn incremental_policy(&self) -> Option<String> {
        (self.incremental_review && self.unclear.is_empty())
            .then(|| digest(&("incremental-review-1", self.fingerprint(), self.valid_ms)))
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
    /// The commit that the task's target is at, read where the delivery will write, or the version
    /// itself once the target has it under later commits. None: it could not be read, or the task has
    /// no target.
    pub tip: Option<String>,
    pub delivered: Delivered,
    pub now: u64,
    /// Whether this Host's reviewer runtime supplies trusted served-model identities.
    pub attests_reviewer_model: bool,
}

/// What the record of the deliveries says about the last acceptance, while its version is the one to
/// judge. Once it is not [`Self::No`], neither a target that moves on nor other rules undo it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Delivered {
    #[default]
    No,
    /// It was begun, and what came of it is not known yet. Nothing else may happen meanwhile.
    Unsettled,
    Yes,
}

impl super::Brief {
    /// What the task asks for. The title is only its name.
    pub(super) fn stamp(&self) -> String {
        digest(&("brief-1", &self.goal, &self.criteria, &self.delivery))
    }
}

impl Facts {
    /// The digest of what is reviewed and accepted. The title is no part of it. Kept for good, so it
    /// is spelled out.
    pub fn brief(&self) -> String {
        self.task.brief.stamp()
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
    /// What whoever works on it was given to put right. Reviewers have to look at each of these too,
    /// also when they only read what changed.
    pub fixes: Vec<Fix>,
    /// The version that is being judged. None while there is work to do.
    pub candidate: Option<Candidate>,
    /// 1, and one more each time the work was sent back.
    pub attempt: u32,
    /// The review round of the candidate.
    pub round: Option<u8>,
    /// Another review can go on from this version, see [`Round::since`]. None: it has to read all.
    pub since: Option<String>,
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
    /// Accepted, and delivered or without a target. Only the user can undo it, by asking for
    /// something else.
    Finished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    /// Another version of Boki wrote part of the record. It may hold a failure.
    OtherBoki,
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
    /// The work has to be put on the new commit, as a new version, see [`Step::Rebase`].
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
    ReviewerModelUnknown,
    /// It has to change, whatever other reviewers say. It can also be about a version before.
    Blocking(Fix),
    Reviews {
        needed: u8,
        have: u8,
        other_model: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fix {
    /// The evidence that asks for it.
    pub evidence: String,
    pub finding: Finding,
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
    /// Put the present version on the commit that its target has moved to, without an agent.
    Rebase,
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
    /// It asked for a change, and whoever worked on it since was told. It never counts as a pass.
    HandedOver,
    /// It is about the version before Boki put it on this base, and the project wants one that has
    /// seen it.
    NotCarried,
    /// The reviewer did not cover the full change or earlier coverage is no longer usable.
    CoverageUnknown,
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
                | Self::Blocking(_)
                | Self::Reviews { .. }
                | Self::ImplementerModelUnknown
                | Self::ReviewerModelUnknown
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

/// The reviews of a task, followed from the first entry to the last. What is over by then is not
/// changed by an answer that comes later: a round keeps its number, and a finding that was handed
/// over stays so.
pub(super) struct Rounds<'a> {
    /// In the order in which they were put up, or put up again.
    versions: Vec<Version<'a>>,
    /// Everyone who worked on them, in the same order.
    makers: Vec<&'a By>,
    /// The number of a version that would be put up now.
    next: u8,
    /// The findings that nobody was given yet.
    waiting: Vec<Found<'a>>,
    /// What the versions of this count have to put right, and the next reviewer looks at.
    fixes: Vec<Found<'a>>,
    /// The findings of a last round. They stay for good.
    last: Vec<Found<'a>>,
}

struct Version<'a> {
    id: &'a str,
    number: u8,
    /// So many of the makers worked on it.
    makers: usize,
    rounds: Vec<&'a Round>,
    answers: Vec<&'a Evidence>,
    /// What was said about the same change on the base before, see [`super::Carried`], and the
    /// round that asked for it.
    carried: Vec<(&'a Round, &'a Evidence)>,
}

#[derive(Clone, Copy)]
struct Found<'a> {
    id: &'a str,
    evidence: &'a Evidence,
    number: u8,
}

impl Found<'_> {
    fn all(found: &[Self]) -> impl Iterator<Item = Fix> {
        found.iter().flat_map(|found| {
            let findings = found.evidence.findings().iter();
            findings.map(|finding| Fix {
                evidence: found.id.to_owned(),
                finding: finding.clone(),
            })
        })
    }
}

impl<'a> Version<'a> {
    fn open(&self) -> impl Iterator<Item = &'a Seat> {
        let seats = self.rounds.iter().flat_map(|round| &round.seats);
        seats.filter(|seat| self.answers.iter().all(|e| !e.answers(&seat.id)))
    }

    /// What was asked for last.
    fn asks(&self) -> Option<Asks<'a>> {
        let carried = self.carried.last().map(|(round, _)| *round);
        self.rounds.last().copied().or(carried).map(Asks::of)
    }

    /// As many independent reviewers as asked for have answered in a round that asked for the same,
    /// and no one is left.
    fn is_read(&self, asks: Asks, makers: &[&By]) -> bool {
        self.is_read_for(asks, makers, |_, _| true)
    }

    fn is_read_for(
        &self,
        asks: Asks,
        makers: &[&By],
        usable: impl Fn(&Round, &Evidence) -> bool,
    ) -> bool {
        let own = self.answers.iter().filter_map(|evidence| {
            let asked = |round: &&&Round| round.seats.iter().any(|it| evidence.answers(&it.id));
            Some((*self.rounds.iter().find(asked)?, *evidence))
        });
        let mut independent = vec![];
        for (round, evidence) in self.carried.iter().copied().chain(own) {
            if let By::Agent(agent) = &evidence.by
                && !evidence.ended()
                && matches!(
                    evidence.fact,
                    Fact::Review {
                        full_input: true,
                        ..
                    }
                )
                && Asks::of(round) == asks
                && usable(round, evidence)
                && Relation::of(agent, &makers[..self.makers]).counts(asks.other_model)
            {
                add(&mut independent, agent, asks.other_model);
            }
        }
        independent.len() >= usize::from(asks.count) && self.open().next().is_none()
    }

    /// Its reviews are over, and found nothing.
    fn passed(&self, makers: &[&By]) -> bool {
        self.asks().is_some_and(|last| self.is_read(last, makers))
            && !self.answers.iter().any(|evidence| evidence.blocks())
    }

    /// The number of a round that would be asked for now. What passed was right for what was asked
    /// for then. When something else is asked for, the count begins again.
    fn number_for(&self, asks: Asks, makers: &[&By]) -> u8 {
        if self.asks().is_some_and(|last| last != asks) && self.passed(makers) {
            1
        } else {
            self.number
        }
    }
}

impl<'a> Rounds<'a> {
    pub fn of(record: &'a Record) -> Self {
        let mut rounds = Self {
            versions: vec![],
            makers: vec![],
            next: 1,
            waiting: vec![],
            fixes: vec![],
            last: vec![],
        };
        let mut working = true;
        for filed in &record.entries {
            match &filed.entry {
                Entry::Candidate(candidate) => {
                    // What came in while there was nothing to send back was told to whoever made
                    // this one. The store has seen to that.
                    if candidate.is_rebased() {
                        // Nobody has put anything right.
                        rounds.close();
                    } else if !working || !rounds.waiting.is_empty() {
                        rounds.hand_over();
                    }
                    working = false;
                    rounds.put_up(record, candidate);
                }
                Entry::SentBack { .. } => {
                    rounds.hand_over();
                    working = true;
                }
                Entry::Asked(round) => rounds.ask(round),
                Entry::Evidence(evidence) => rounds.answer(&filed.request, evidence),
                Entry::Accepted(_) => {}
            }
        }
        rounds
    }

    /// A round that everybody passed ends the count, so that a target which moves later does not use
    /// it up. One that was cut short keeps it.
    fn close(&mut self) {
        let Some(last) = self.versions.last() else {
            return;
        };
        self.next = last.number;
        if last.passed(&self.makers) {
            self.next = 1;
            self.fixes.clear();
        }
    }

    /// What is known by now goes to whoever makes the next version.
    fn hand_over(&mut self) {
        self.close();
        if let Some(worst) = self.waiting.iter().map(|found| found.number).max() {
            self.next = ROUNDS_MAX.min(worst + 1);
            self.fixes.append(&mut self.waiting);
        }
    }

    fn put_up(&mut self, record: &'a Record, candidate: &'a Candidate) {
        self.makers.extend(&candidate.implementers);
        let before = self.versions.iter().position(|v| v.id == candidate.id);
        let (rounds, answers) = before
            .map(|before| self.versions.remove(before))
            .map_or_else(Default::default, |known| (known.rounds, known.answers));
        let carried = record.evidence().filter_map(|(id, evidence)| {
            let Fact::Review { review, .. } = &evidence.fact else {
                return None;
            };
            let (round, _) = record.seat(review)?;
            let is_in = candidate.carried().iter().any(|it| it == id);
            is_in.then_some((round, evidence))
        });
        self.versions.push(Version {
            id: &candidate.id,
            number: self.next,
            makers: self.makers.len(),
            rounds,
            answers,
            carried: carried.collect(),
        });
    }

    fn ask(&mut self, round: &'a Round) {
        let known = |version: &Version| version.id == round.candidate;
        let Some(at) = self.versions.iter().position(known) else {
            return;
        };
        let version = &mut self.versions[at];
        let number = version.number_for(Asks::of(round), &self.makers);
        if number < version.number {
            self.fixes.clear();
        }
        version.number = number;
        version.rounds.push(round);
    }

    fn answer(&mut self, id: &'a str, evidence: &'a Evidence) {
        let known = |version: &&mut Version| version.id == evidence.candidate;
        let Some(version) = self.versions.iter_mut().find(known) else {
            return;
        };
        let asked = |round: &Round| round.seats.iter().any(|seat| evidence.answers(&seat.id));
        if !version.rounds.iter().any(|round| asked(round)) {
            return;
        }
        let found = Found {
            id,
            evidence,
            number: version.number,
        };
        version.answers.push(evidence);
        if evidence.blocks() {
            let last = found.number >= ROUNDS_MAX;
            let list = if last {
                &mut self.last
            } else {
                &mut self.waiting
            };
            list.push(found);
        }
    }

    fn version(&self, candidate: &str) -> Option<&Version<'a>> {
        self.versions.iter().find(|v| v.id == candidate)
    }

    /// The seats that have no answer yet.
    pub fn open(&self, candidate: &str) -> Vec<&'a Seat> {
        let version = self.version(candidate);
        version.into_iter().flat_map(Version::open).collect()
    }

    /// The round of a version that was reviewed.
    fn number(&self, candidate: &str) -> Option<u8> {
        let version = self.version(candidate)?;
        (!version.rounds.is_empty()).then_some(version.number)
    }

    /// What has to change before anything goes on.
    fn blocking(&self) -> Vec<Found<'a>> {
        self.last.iter().chain(&self.waiting).copied().collect()
    }

    /// A full review of an earlier version can supply coverage. A round still needs new
    /// answers about the current candidate even when its reviewers can focus on what changed.
    pub fn since(&self, record: &Record, candidate: &Candidate, facts: &Facts) -> Option<String> {
        let policy = facts.policy.as_ref()?;
        let stamp = policy.incremental_policy()?;
        let (count, other_model) = policy.reviews()?;
        let asks = Asks {
            count,
            other_model,
            brief: &facts.brief(),
        };
        let at = self
            .versions
            .iter()
            .position(|version| version.id == candidate.id)?;
        if self.versions[at].number_for(asks, &self.makers) == 1 {
            return None;
        }
        // One of the version before counts for this one only as long as the project allows that.
        let is_for = |version: &str, evidence: &Evidence| {
            evidence.candidate == version || policy.carry_reviews
        };
        let full = |round: &Round, evidence: &Evidence| {
            round.since.is_none()
                && round.incremental_policy.as_deref() == Some(stamp.as_str())
                && !expired(policy.valid_ms, facts.now, evidence.at)
        };
        self.versions[..at].iter().rev().find_map(|before| {
            let version = record.known(before.id)?;
            (version.base == candidate.base
                && version.repository == candidate.repository
                && version.target == candidate.target
                && before.is_read_for(asks, &self.makers, |round, evidence| {
                    is_for(before.id, evidence) && full(round, evidence)
                }))
            .then(|| before.id.to_owned())
        })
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

fn expired(valid_ms: Option<u64>, now: u64, at: u64) -> bool {
    valid_ms.is_some_and(|valid| now.saturating_sub(at) > valid)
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
        expired(valid, self.facts.now, evidence.at)
    }

    /// What a review of the version that `evidence` is about can start from. After a new base that
    /// is still the version that was read.
    fn since(&self, evidence: &Evidence) -> Option<String> {
        let version = self.record.known(&evidence.candidate)?;
        self.rounds.since(self.record, version, self.facts)
    }

    /// `counted` are the reviewers whose pass counts already.
    fn worth(&self, id: &str, evidence: &'a Evidence, counted: &mut Vec<&'a Agent>) -> Worth {
        // What has to change stays so, whatever became of the target, the policy or the time.
        if self.rounds.blocking().iter().any(|found| found.id == id) {
            return Worth::Counts;
        }
        let carried = |current: &Candidate| current.carried().iter().any(|it| it == id);
        let its = |current: &&Candidate| current.id == evidence.candidate || carried(current);
        let Some(current) = self.current.filter(its) else {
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
            Fact::Review {
                review, full_input, ..
            } => {
                let Some(policy) = &self.facts.policy else {
                    return Worth::NotTrusted;
                };
                let round = self.record.seat(review).map(|(round, _)| round);
                if current.id != evidence.candidate && !policy.carry_reviews {
                    return Worth::NotCarried;
                }
                if round.is_none_or(|round| round.policy != policy.fingerprint()) {
                    return Worth::OtherPolicy;
                }
                if round.is_none_or(|round| round.brief != self.facts.brief()) {
                    return Worth::OtherBrief;
                }
                if self.expired(evidence) {
                    return Worth::Expired;
                }
                if !*full_input {
                    return Worth::CoverageUnknown;
                }
                if let Some(round) = round
                    && let Some(since) = &round.since
                    && (round.incremental_policy != policy.incremental_policy()
                        || self.since(evidence).as_ref() != Some(since))
                {
                    return Worth::CoverageUnknown;
                }
                let By::Agent(reviewer) = &evidence.by else {
                    return Worth::NotIndependent;
                };
                let relation = Relation::of(reviewer, &self.record.implementers(&current.id));
                let other_model = policy.reviews().is_some_and(|(_, other)| other);
                if relation == Relation::Implementer {
                    return Worth::NotIndependent;
                }
                if !relation.counts(other_model)
                    || (other_model && !self.facts.attests_reviewer_model)
                {
                    return Worth::NotOtherModel;
                }
                // What it wanted was handed over, so it doesn't stop this version. It is no pass.
                if evidence.blocks() {
                    return Worth::HandedOver;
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
        let runs = self.record.evidence().filter_map(|(id, other)| {
            let same = other.candidate == evidence.candidate && other.by == By::Boki;
            match &other.fact {
                Fact::Check {
                    check: its,
                    definition: defined,
                    outcome,
                } if same && its == check && defined == definition => {
                    Some((id, other.at, *outcome))
                }
                _ => None,
            }
        });
        let runs: Vec<_> = runs.collect();
        // The one that was reported last. But a report can be late, so a pass does not take the place
        // of a run that ended after it without passing.
        let valid = runs.last().map(|last| {
            let later = runs
                .iter()
                .rfind(|(_, ended, outcome)| *outcome != Outcome::Passed && *ended > last.1);
            later.unwrap_or(last).0
        });
        if valid != Some(id) {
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
    if facts.delivered != Delivered::No {
        return None;
    }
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
    // Work that goes nowhere, or is there, is done with, whatever becomes of the project.
    let goes_on =
        facts.delivered == Delivered::No && case.current.is_some_and(|now| now.target.is_some());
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

/// The reviews of the present version that would still count for exactly the same change on another
/// base: those that count now, but for the target that has moved.
pub(crate) fn carries(record: &Record, facts: &Facts, of: &Candidate) -> Vec<String> {
    if !facts.policy.as_ref().is_some_and(|it| it.carry_reviews) {
        return vec![];
    }
    let there = Facts {
        tip: Some(of.base.clone()),
        ..facts.clone()
    };
    let judged = decide(record, &there).evidence;
    let judged = record.evidence().zip(judged);
    let counts = judged.filter(|((id, evidence), judged)| {
        let its = evidence.candidate == of.id || of.carried().iter().any(|it| it == id);
        let passes = matches!(
            evidence.fact,
            Fact::Review {
                opinion: Opinion::Passes { .. },
                ..
            }
        );
        its && passes && judged.worth == Worth::Counts
    });
    counts.map(|((id, _), _)| id.to_owned()).collect()
}

pub fn decide(record: &Record, facts: &Facts) -> Verdict {
    let current = record.candidate();
    let rounds = Rounds::of(record);
    let since = current.and_then(|now| rounds.since(record, now, facts));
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
    let is_there =
        |candidate: &Candidate| candidate.target.is_none() || facts.delivered == Delivered::Yes;
    let finished = holds && current.is_some_and(is_there);
    let blocking = !finished && !rounds.blocking().is_empty();
    let blocked = blocking && !rounds.last.is_empty();

    let mut missing = vec![];
    let mut steps = vec![];
    if !record.unread.is_empty() {
        missing.push(Missing::OtherBoki);
    }
    let findings = Found::all(&rounds.blocking())
        .map(Missing::Blocking)
        .collect::<Vec<_>>();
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
        let unattested = other_model && !facts.attests_reviewer_model;
        if unattested {
            missing.push(Missing::ReviewerModelUnknown);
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
            // Findings that are open stay so.
            if matches!(case.target, Some(Missing::TargetMoved { .. })) {
                steps.push(Step::Rebase);
            }
        }
        if !blocking {
            steps.push(Step::Submit);
            if checks && !case.moved() {
                steps.push(Step::RunChecks);
            }
            if verified && !hopeless && !unattested && asked < usize::from(needed) {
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
    if !record.unread.is_empty()
        || record.room() == Room::None
        || facts.delivered == Delivered::Unsettled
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
        fixes: Found::all(&rounds.fixes).collect(),
        round: current.and_then(|now| rounds.number(&now.id)),
        since,
        candidate: current.cloned(),
        attempt: record.attempt(),
        accepted,
    }
}
