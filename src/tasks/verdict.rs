//! What a piece of work still needs before the user can accept it, and what may be done next. It is
//! worked out from the facts at hand and from nothing else, and no one else works it out: a screen
//! shows it, and [`super::EvidenceStore`] refuses what it does not allow.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::evidence::{
    Agent, By, Candidate, Evidence, Fact, Finding, Opinion, Outcome, Record, Repository, Round,
    Seat, digest,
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
    pub fn fingerprint(&self) -> String {
        digest(self)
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
    /// The last round of reviews found something that has to change. Nothing goes on by itself.
    Blocked,
    /// Accepted, and it goes nowhere. This is for good.
    Finished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    /// Part of the record needs a newer Boki. It may hold a failure.
    NewerBoki,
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
    /// It has to change, whatever other reviewers say.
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
    /// False once there is another version, or its target has moved.
    pub holds: bool,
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
            Self::OpenReview(_) | Self::Blocking { .. } | Self::Reviews { .. }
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

/// What reviewers have said about one candidate, apart from what the present policy makes of it.
pub(super) struct Standing<'a> {
    pub round: &'a Round,
    pub open: Vec<&'a Seat>,
    pub blocking: Vec<(&'a str, &'a Finding)>,
    /// As many independent reviewers as the round asked for have answered, and no one is left.
    pub complete: bool,
}

impl<'a> Standing<'a> {
    pub fn of(record: &'a Record, candidate: &str) -> Option<Self> {
        let rounds = || record.rounds().filter(|round| round.candidate == candidate);
        let round = rounds().next_back()?;
        let mut answered = BTreeSet::new();
        let mut independent = vec![];
        let mut blocking = vec![];
        let implementers = record.implementers(candidate);
        for (id, evidence) in record.evidence().filter(|(_, e)| e.candidate == candidate) {
            let Fact::Review { review, opinion } = &evidence.fact else {
                continue;
            };
            answered.insert(review.as_str());
            if let Opinion::Blocks { findings } = opinion {
                blocking.extend(findings.iter().map(|finding| (id, finding)));
            }
            if let (By::Agent(agent), false) = (&evidence.by, *opinion == Opinion::Ended)
                && Relation::of(agent, &implementers).counts(round.other_model)
            {
                add(&mut independent, agent, round.other_model);
            }
        }
        let open: Vec<_> = rounds()
            .flat_map(|round| &round.seats)
            .filter(|seat| !answered.contains(seat.id.as_str()))
            .collect();
        Some(Self {
            round,
            complete: open.is_empty() && independent.len() >= usize::from(round.count),
            open,
            blocking,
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

/// The number of the next round, and the candidate that it can start from. Only what changed since
/// then has to be read again. None: all of it.
///
/// The number grows with each round that asks for a fix. One that everybody passed ends the count,
/// so that a target which moves later does not use it up. One that was cut short keeps it.
pub(super) fn next_round(record: &Record, candidate: &str) -> (u8, Option<String>) {
    let Some(last) = record.rounds().next_back() else {
        return (1, None);
    };
    if last.candidate == candidate {
        return (last.number, last.since.clone());
    }
    let before = Standing::of(record, &last.candidate);
    let (complete, blocked) =
        before.map_or((false, false), |b| (b.complete, !b.blocking.is_empty()));
    match (blocked, complete) {
        (false, true) => (1, None),
        (false, false) => (last.number, last.since.clone()),
        (true, true) => (last.number + 1, Some(last.candidate.clone())),
        (true, false) => (last.number + 1, last.since.clone()),
    }
}

struct Case<'a> {
    record: &'a Record,
    facts: &'a Facts,
    current: Option<&'a Candidate>,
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
        // What has to change stays so, whatever became of the target, the policy or the time.
        if let Fact::Review {
            opinion: Opinion::Blocks { .. },
            ..
        } = &evidence.fact
        {
            return Worth::Counts;
        }
        if self.moved() {
            return Worth::OtherBase;
        }
        match &evidence.fact {
            Fact::Screenshot => Worth::ToLookAt,
            Fact::Check {
                check,
                definition,
                outcome,
            } => self.check_worth(id, evidence, check, definition, *outcome),
            Fact::Review {
                opinion: Opinion::Ended,
                ..
            } => Worth::NoAnswer,
            Fact::Review { review, .. } => {
                let Some(policy) = &self.facts.policy else {
                    return Worth::NotTrusted;
                };
                if self.record.policy_of(review) != Some(policy.fingerprint().as_str()) {
                    return Worth::OtherPolicy;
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
        check: &str,
        definition: &str,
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
        // Reports can come in any order, so the time of the run decides, and then the worse one.
        let run = |id: &str, at: u64, outcome: Outcome| (at, outcome, id.to_owned());
        let last = self.record.evidence().filter_map(|(id, other)| {
            let Fact::Check {
                check: its,
                definition: defined,
                outcome,
            } = &other.fact
            else {
                return None;
            };
            let same = other.candidate == evidence.candidate && other.by == By::Boki;
            (same && its == check && defined == definition).then(|| run(id, other.at, *outcome))
        });
        if last.max() != Some(run(id, evidence.at, outcome)) {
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
    if candidate.repository != facts.repository {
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

pub fn decide(record: &Record, facts: &Facts) -> Verdict {
    let current = record.candidate();
    let case = Case {
        record,
        facts,
        current,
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
    let reviews = current.and_then(|candidate| Standing::of(record, &candidate.id));
    let accepted = record.accepted().map(|(filed, candidate)| Accepted {
        request: filed.request.clone(),
        candidate: candidate.to_owned(),
        at: filed.at,
        holds: current
            .is_some_and(|now| now.id == candidate && (now.target.is_none() || !case.moved())),
    });

    let mut missing = vec![];
    let mut steps = vec![];
    let holds = accepted.as_ref().is_some_and(|accepted| accepted.holds);
    let finished = holds && current.is_some_and(|candidate| candidate.target.is_none());
    if !record.newer.is_empty() {
        missing.push(Missing::NewerBoki);
    }
    let blocking = reviews.as_ref().is_some_and(|r| !r.blocking.is_empty());
    let blocked = blocking
        && reviews
            .as_ref()
            .is_some_and(|r| r.round.number >= ROUNDS_MAX);
    if current.is_none() {
        missing.push(Missing::NoCandidate);
        steps.push(Step::Submit);
    } else if !finished {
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
        let mut open = 0;
        if let Some(reviews) = &reviews {
            open = reviews.open.len();
            let blocking = reviews
                .blocking
                .iter()
                .map(|(id, finding)| Missing::Blocking {
                    evidence: (*id).to_owned(),
                    finding: (*finding).clone(),
                });
            missing.extend(blocking);
            missing.extend(
                reviews
                    .open
                    .iter()
                    .copied()
                    .cloned()
                    .map(Missing::OpenReview),
            );
        }
        let (needed, other_model) = needed.unwrap_or_default();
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
            if verified && usize::from(have) + open < usize::from(needed) {
                steps.push(Step::AskReview);
            }
            if missing.is_empty() && !holds {
                steps.push(Step::Accept);
            }
            let there = current.is_some_and(|now| facts.tip.as_ref() == Some(&now.commit));
            if missing.is_empty() && holds && !there {
                steps.push(Step::Deliver);
            }
        }
    }
    if !record.newer.is_empty()
        || matches!(facts.task.state, TaskState::Paused | TaskState::Cancelled)
    {
        steps.clear();
    }

    let stage = if current.is_none() {
        Stage::Working
    } else if finished {
        Stage::Finished
    } else if blocked {
        Stage::Blocked
    } else if holds && !blocking {
        Stage::ToDeliver
    } else if missing.is_empty() {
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
        candidate: current.cloned(),
        attempt: record.attempt(),
        round: reviews.map(|reviews| reviews.round.number),
        accepted,
    }
}
