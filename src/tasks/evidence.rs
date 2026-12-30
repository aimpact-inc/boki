//! What is known about the versions of a task's work: which ones there were, what was checked, what
//! reviewers said, and what the user decided. It is one list per task that only ever grows, and
//! [`super::decide`] reads the present state from it.

use std::sync::Arc;

use byok_kernel::TenantId;
use byok_store::runs::{Place, RowChange, RowCheck, RunStore as _, write_rows};
use byok_store::{SqliteStore, StoreError};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::verdict::{CheckGap, Facts, Missing, Relation, Rounds, Step, carries, decide};
use super::{ID_MAX, TEXT_MAX, Task, TaskError, names_a_check, text};
use crate::board::sha256_hex;
use crate::rows::{MAX_CAS_RETRIES, json_change, keys};

const ENTRIES: &str = "boki.task_evidence";
/// One row per task. Its revision is the number of entries, and each entry moves it.
const HEADS: &str = "boki.task_evidence_head";
/// Where [`super::TaskStore`] keeps the tasks. Read here only for their revisions.
const TASKS: &str = "boki.task";
const TASK: &str = "task";

/// The format of the entries that this build writes. Any new field or kind needs the next number. A
/// task with an entry that this build can't read is shown, and nothing is added to it.
const FORMAT: u32 = 4;

/// What the older ones lack has a true default at its type. No released build wrote format 2.
fn is_readable(format: u32) -> bool {
    matches!(format, 1 | 3 | FORMAT)
}

const REQUEST_MAX: usize = 128;
const REFERENCE_MAX: usize = 1_024;
const ENTRIES_MAX: usize = 1_000;
/// So many of them are kept for what can stop a delivery.
const ENTRIES_KEPT: usize = 100;
const LIST_MAX: usize = 50;

pub(crate) const RECORD_FULL: &str = "Boki keeps no more about this task.";
/// The answer to a version that was sent back and is put up again.
pub(crate) const SAME_AGAIN: &str = "Nothing has changed since this was sent back.";

pub(crate) const MOVED_AGAIN: &str = "The delivery branch has moved again. Try again.";

/// A GitHub repository, whatever it is called now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    /// Without regard to case.
    pub host: String,
    pub id: u64,
}

/// One version of the work. Nothing in it ever changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    /// Made from the four fields below it, so that the same version keeps what is known about it
    /// when it is put up again.
    pub id: String,
    pub repository: Repository,
    pub base: String,
    pub commit: String,
    /// The ref that it is for. None: it goes nowhere.
    pub target: Option<String>,
    /// Everyone who changed the work since the version before.
    pub implementers: Vec<By>,
    /// What the makers had in their folder and is not in it. Empty: nothing that is known.
    pub limits: String,
    #[serde(default)]
    pub origin: Origin,
}

/// Where a version comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    /// Its implementers worked on it.
    #[default]
    Run,
    /// Boki put the change of the version right before it, `of`, on a new base. Nobody worked on it.
    Rebase {
        of: String,
        /// None: whatever was reviewed has to be reviewed again.
        carried: Option<Carried>,
    },
}

/// Reviews of the version before that can count for the rebased one too, though the reviewers have
/// not seen the new base. The ground is that both make exactly the same change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carried {
    /// The digest of the patch, which is the same for both.
    pub patch: String,
    /// The ids of the answers. At least one.
    pub reviews: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum By {
    /// Boki ran it itself.
    Boki,
    User,
    Agent(Agent),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    /// Who it is to Boki, whatever name it shows or reports.
    pub id: String,
    /// The run in which it did this.
    pub run: String,
    /// The one that really ran, as its runtime reported it, and always by the same name: an alias
    /// would make it look like another one. None: nobody knows.
    pub model: Option<String>,
}

/// One thing that is known about one candidate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub candidate: String,
    pub fact: Fact,
    pub by: By,
    /// What it looked at.
    pub covers: String,
    /// What it left out. Empty: nothing that is known.
    pub limits: String,
    /// When it ended, which can be long before it is reported.
    pub at: u64,
    /// Where the output, the answer or the picture is. Never what is in it.
    pub artifact: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Fact {
    Check {
        check: String,
        /// The fingerprint of what ran, and how.
        definition: String,
        outcome: Outcome,
    },
    Review {
        /// The [`Seat::id`] that it answers for.
        review: String,
        opinion: Opinion,
        /// The full textual diff was sent and the runtime accounted for the input.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        full_input: bool,
    },
    /// For a person to look at.
    Screenshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Passed,
    Unfinished,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Opinion {
    Passes {
        /// What could be better, and need not be.
        remarks: Vec<Finding>,
    },
    Blocks {
        /// What has to change. At least one.
        findings: Vec<Finding>,
    },
    /// The reviewer is gone without an answer.
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub problem: String,
    pub advice: String,
    /// Where it can be seen.
    pub evidence: String,
}

/// Reviewers who were asked about one candidate at the same time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    pub candidate: String,
    /// Read what changed since this candidate, and what that touches. None: read all of it.
    pub since: Option<String>,
    /// The fingerprint of the policy that asked for it.
    pub policy: String,
    /// The rules and lifetime under which full coverage can be reused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incremental_policy: Option<String>,
    /// The digest of the goal, the conditions and the target that the work was read against.
    pub brief: String,
    pub count: u8,
    pub other_model: bool,
    pub seats: Vec<Seat>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seat {
    /// The Host's own id of this review, never used before in this task.
    pub id: String,
    /// The [`Agent::id`] of who was asked.
    pub reviewer: String,
    /// The model that was asked for. The answer tells which one really ran.
    pub model: Option<String>,
    /// The fingerprint of all that the reviewer is given.
    pub input: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    Candidate(Candidate),
    Asked(Round),
    Evidence(Evidence),
    /// The next version belongs to a new attempt.
    SentBack {
        candidate: String,
        /// In the words of the user. Empty when Boki sent it back.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
        by: Sender,
    },
    Accepted(Acceptance),
}

/// Who sent a version back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Sender {
    User,
    /// Nobody pressed anything: these checks failed. At least one.
    Boki {
        failed: Vec<FailedCheck>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedCheck {
    pub check: String,
    /// The id of its result.
    pub evidence: String,
    /// What two attempts can be compared by. Boki doesn't read the output, so all that it knows of
    /// an error is what ran: the definition of the check.
    pub errors: Vec<String>,
}

/// Only that the user takes this version. Whether it was delivered is kept elsewhere.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acceptance {
    pub candidate: String,
    /// The fingerprint of the policy, and the digest of the goal, the conditions and the target, that
    /// it was accepted under.
    pub policy: String,
    pub brief: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filed {
    /// The request that added it. It is also the id of the evidence in it.
    pub request: String,
    /// The digest of what was asked for.
    input: String,
    pub at: u64,
    pub entry: Entry,
}

/// Everything that is kept about the work on one task, the oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub entries: Vec<Filed>,
    /// Keys of what only another version of Boki can read, a newer or an older one. None of it is in
    /// `entries`, so it may hold anything, also a failure.
    pub unread: Vec<String>,
    revision: u64,
}

/// What there is still room for in the record of a task.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Room {
    ForAll,
    /// Only for what takes away from the present version.
    ForFailures,
    None,
}

/// What the Host tells. No part of it is a decision of the user.
#[derive(Clone, Debug, Serialize)]
pub enum HostStep {
    Submit(Submission),
    /// Put up the present version on the commit where its target is now.
    Rebase(Rebase),
    /// Ask these reviewers, at the same time.
    Ask {
        candidate: String,
        /// The prior version actually used in the frozen input.
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<String>,
        seats: Vec<Seat>,
    },
    /// Also taken for an older candidate, whose place it does not change.
    Report(Evidence),
}

#[derive(Clone, Debug, Serialize)]
pub struct Submission {
    /// The attempt that made it. One that has been sent back since can put up nothing more.
    pub attempt: u32,
    /// The candidate that was there when this one was made.
    pub replaces: Option<String>,
    pub base: String,
    pub commit: String,
    /// The [`Record::revision`] whose findings its makers were given. When one has come in since, they
    /// have to look at it first, because this version will be taken for one that puts it right. It is not
    /// kept, and is no part of what makes two requests the same.
    #[serde(skip)]
    pub told: u64,
    /// Everyone who changed the work since then.
    pub implementers: Vec<By>,
    pub limits: String,
}

/// The change of a version on a new base, made by Boki alone.
#[derive(Clone, Debug, Serialize)]
pub struct Rebase {
    /// The present version.
    pub of: String,
    pub base: String,
    pub commit: String,
    /// The digest of its patch, when that is exactly the patch of `of`.
    pub same_patch: Option<String>,
}

/// What the user at this computer decides. It has no `Deserialize`, so that no message, tool or
/// phone can be read as one.
#[derive(Clone, Debug, Serialize)]
pub enum UserStep {
    Screenshot { candidate: String, artifact: String },
    Accept { candidate: String },
    SendBack { candidate: String, reason: String },
}

/// What the user had in front of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// [`super::Task::revision`].
    pub task: u64,
    /// [`Record::revision`].
    pub record: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    /// The candidate of [`HostStep::Submit`] and [`HostStep::Rebase`], otherwise the request.
    pub id: String,
    pub revision: u64,
    /// False when it was there before.
    pub new: bool,
}

enum Asked {
    Host(HostStep),
    User(UserStep, Seen),
}

#[derive(Serialize, Deserialize)]
struct Head {
    format: u32,
}

#[derive(Serialize)]
struct Row<'a> {
    format: u32,
    #[serde(flatten)]
    filed: &'a Filed,
}

impl Candidate {
    fn new(
        repository: Repository,
        target: Option<String>,
        submission: &Submission,
    ) -> Result<Self, TaskError> {
        let Submission {
            base,
            commit,
            implementers,
            limits,
            ..
        } = submission;
        if implementers.is_empty() || implementers.len() > LIST_MAX {
            return Err(TaskError::Refused("Boki can’t tell who made this version."));
        }
        implementers.iter().try_for_each(By::check)?;
        bounded(limits)?;
        Ok(Self {
            implementers: implementers.clone(),
            limits: limits.clone(),
            ..Self::at(repository, target, base, commit)?
        })
    }

    /// The change of `self` on another base.
    fn moved(&self, rebase: &Rebase, carried: Option<Carried>) -> Result<Self, TaskError> {
        let (repository, target) = (self.repository.clone(), self.target.clone());
        Ok(Self {
            implementers: vec![By::Boki],
            limits: self.limits.clone(),
            origin: Origin::Rebase {
                of: self.id.clone(),
                carried,
            },
            ..Self::at(repository, target, &rebase.base, &rebase.commit)?
        })
    }

    /// Without its makers.
    fn at(
        repository: Repository,
        target: Option<String>,
        base: &str,
        commit: &str,
    ) -> Result<Self, TaskError> {
        if ![base, commit].into_iter().all(is_commit) {
            return Err(TaskError::Refused("Boki can’t tell which version this is."));
        }
        let repository = repository.normal();
        word(&repository.host, ID_MAX)?;
        // Kept for good, so it is spelled out.
        let id = digest(&(&repository.host, repository.id, base, commit, &target));
        Ok(Self {
            id: format!("candidate-{}", &id[..32]),
            repository,
            base: base.to_owned(),
            commit: commit.to_owned(),
            target,
            implementers: vec![],
            limits: String::new(),
            origin: Origin::Run,
        })
    }

    /// The reviews of the version before that this one was given.
    pub fn carried(&self) -> &[String] {
        match &self.origin {
            Origin::Rebase {
                carried: Some(carried),
                ..
            } => &carried.reviews,
            _ => &[],
        }
    }

    pub fn is_rebased(&self) -> bool {
        matches!(self.origin, Origin::Rebase { .. })
    }

    /// Whether Boki made it of this version.
    pub(crate) fn is_of(&self, version: &str) -> bool {
        matches!(&self.origin, Origin::Rebase { of, .. } if of == version)
    }
}

impl By {
    fn check(&self) -> Result<(), TaskError> {
        match self {
            Self::Agent(agent) => agent.check(),
            Self::Boki | Self::User => Ok(()),
        }
    }
}

impl Agent {
    fn check(&self) -> Result<(), TaskError> {
        word(&self.id, ID_MAX)?;
        word(&self.run, ID_MAX)?;
        self.model.iter().try_for_each(|model| word(model, ID_MAX))
    }
}

impl Evidence {
    fn check(&self) -> Result<(), TaskError> {
        self.by.check()?;
        word(&self.artifact, REFERENCE_MAX)?;
        written(&self.covers)?;
        bounded(&self.limits)?;
        match &self.fact {
            Fact::Check {
                check, definition, ..
            } => {
                if !names_a_check(check) {
                    return Err(TaskError::Refused("A part of this report is missing."));
                }
                word(definition, ID_MAX)
            }
            Fact::Review { opinion, .. } => opinion.check(),
            Fact::Screenshot => Ok(()),
        }
    }
}

impl Evidence {
    /// What has to change. Empty for anything but a reviewer who says so.
    pub(super) fn findings(&self) -> &[Finding] {
        match &self.fact {
            Fact::Review {
                opinion: Opinion::Blocks { findings },
                ..
            } => findings,
            _ => &[],
        }
    }

    pub(super) fn blocks(&self) -> bool {
        !self.findings().is_empty()
    }

    /// Whether it is about this seat, also when nobody answered.
    pub(super) fn answers(&self, seat: &str) -> bool {
        matches!(&self.fact, Fact::Review { review, .. } if review == seat)
    }

    pub(super) fn ended(&self) -> bool {
        matches!(
            self.fact,
            Fact::Review {
                opinion: Opinion::Ended,
                ..
            }
        )
    }
}

impl Repository {
    pub(super) fn normal(&self) -> Self {
        Self {
            host: self.host.trim().to_ascii_lowercase(),
            id: self.id,
        }
    }
}

impl Opinion {
    fn check(&self) -> Result<(), TaskError> {
        let findings = match self {
            Self::Ended => return Ok(()),
            Self::Passes { remarks } => remarks,
            Self::Blocks { findings } if findings.is_empty() => {
                return Err(TaskError::Refused("This review doesn’t say what is wrong."));
            }
            Self::Blocks { findings } => findings,
        };
        if findings.len() > LIST_MAX {
            return Err(TaskError::Refused("This review has too many findings."));
        }
        findings.iter().try_for_each(|finding| {
            written(&finding.problem)?;
            written(&finding.advice)?;
            word(&finding.evidence, REFERENCE_MAX)
        })
    }
}

impl Entry {
    fn blocks(&self) -> bool {
        matches!(self, Self::Evidence(evidence) if evidence.blocks())
    }

    fn candidate(&self) -> &str {
        match self {
            Self::Candidate(candidate) => &candidate.id,
            Self::Asked(Round { candidate, .. })
            | Self::Evidence(Evidence { candidate, .. })
            | Self::SentBack { candidate, .. }
            | Self::Accepted(Acceptance { candidate, .. }) => candidate,
        }
    }
}

impl Record {
    /// What a decision about this record has to name.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// For the commit of whoever acts on a verdict about this record, such as a delivery. It fails
    /// when anything was added since, or when the user has paused, cancelled or edited the task. The
    /// record has to be the one of `task`, and not empty.
    pub fn checks(&self, task: &Task) -> [RowCheck; 2] {
        let head = RowCheck {
            area: HEADS.into(),
            key: task.id.clone(),
            revision: self.revision,
        };
        [head, unchanged(task)]
    }

    fn after(&self, revision: u64) -> Result<&[Filed], TaskError> {
        let after = usize::try_from(revision).ok();
        after
            .and_then(|after| self.entries.get(after..))
            .ok_or(TaskError::Stale)
    }

    pub(super) fn room(&self) -> Room {
        match self.entries.len() {
            ENTRIES_MAX.. => Room::None,
            len if len >= ENTRIES_MAX - ENTRIES_KEPT => Room::ForFailures,
            _ => Room::ForAll,
        }
    }

    pub fn attempt(&self) -> u32 {
        let back = |filed: &&Filed| matches!(filed.entry, Entry::SentBack { .. });
        1 + self.entries.iter().filter(back).count() as u32
    }

    /// The one to judge. None: there is none yet, or it was sent back.
    pub fn candidate(&self) -> Option<&Candidate> {
        let mut entries = self.entries.iter().rev();
        entries.find_map(|filed| match &filed.entry {
            Entry::Candidate(candidate) => Some(Some(candidate)),
            Entry::SentBack { .. } => Some(None),
            _ => None,
        })?
    }

    /// Whether a reviewer who was asked has not answered yet, whichever version that was about.
    pub fn is_being_read(&self) -> bool {
        let mut seats = self.rounds().flat_map(|round| &round.seats);
        seats.any(|seat| !self.evidence().any(|(_, it)| it.answers(&seat.id)))
    }

    /// Whether the present version can be sent back and another one put up.
    pub fn has_room_for_another(&self) -> bool {
        self.entries.len() + 1 < ENTRIES_MAX - ENTRIES_KEPT
    }

    /// What Boki has sent back by itself, the newest last.
    pub fn fixes(&self) -> impl DoubleEndedIterator<Item = &[FailedCheck]> {
        self.entries.iter().filter_map(|filed| match &filed.entry {
            Entry::SentBack {
                by: Sender::Boki { failed },
                ..
            } => Some(failed.as_slice()),
            _ => None,
        })
    }

    /// Sends the present version back because of the checks that failed, for the commit of the run
    /// that puts it right: without that, nobody would work on it. The rows fail when anything was
    /// added since. Afterwards this is the record as they leave it.
    pub(crate) fn send_back(
        &mut self,
        request: &str,
        facts: &Facts,
    ) -> Result<(RowCheck, Vec<RowChange>), TaskError> {
        let verdict = decide(self, facts);
        let version = self.candidate().ok_or(TaskError::Stale)?;
        let definition = |id: &str| {
            let (_, evidence) = self.evidence().find(|(known, _)| *known == id)?;
            match &evidence.fact {
                Fact::Check { definition, .. } => Some(definition.clone()),
                _ => None,
            }
        };
        let failed = verdict.missing.iter().filter_map(|missing| match missing {
            Missing::Check {
                check,
                why: CheckGap::Failed { evidence },
            } => Some(FailedCheck {
                check: check.clone(),
                errors: vec![definition(evidence)?],
                evidence: evidence.clone(),
            }),
            _ => None,
        });
        let failed: Vec<_> = failed.collect();
        if failed.is_empty() || !verdict.allows(Step::SendBack) || !self.unread.is_empty() {
            return Err(TaskError::Stale);
        }
        let by = Sender::Boki { failed };
        let filed = Filed {
            request: request.to_owned(),
            input: digest(&by),
            at: facts.now,
            entry: Entry::SentBack {
                candidate: version.id.clone(),
                reason: String::new(),
                by,
            },
        };
        let rows = self.rows(&facts.task.id, &filed)?;
        self.revision += 1;
        self.entries.push(filed);
        Ok((unchanged(&facts.task), rows))
    }

    /// Of two that decided on the same record only one moves the head.
    fn rows(&self, task: &str, filed: &Filed) -> Result<Vec<RowChange>, StoreError> {
        let before = (self.revision > 0).then_some(self.revision);
        let head = Head { format: FORMAT };
        let head = json_change(HEADS, task.to_owned(), before, &head, vec![])?;
        let revision = self.revision + 1;
        let row = Row {
            format: FORMAT,
            filed,
        };
        let place = Place {
            index: TASK.into(),
            group: task.to_owned(),
            at: revision,
        };
        let key = format!("{task}/{revision}");
        let row = json_change(ENTRIES, key, None, &row, vec![place])?;
        Ok(vec![head, row])
    }

    /// All of them, the newest last.
    pub fn candidates(&self) -> impl DoubleEndedIterator<Item = &Candidate> {
        self.entries.iter().filter_map(|filed| match &filed.entry {
            Entry::Candidate(candidate) => Some(candidate),
            _ => None,
        })
    }

    /// Those of earlier attempts. None of them can be put up again.
    pub(crate) fn sent_back(&self) -> impl Iterator<Item = &Candidate> {
        let back = |filed: &Filed| matches!(filed.entry, Entry::SentBack { .. });
        let until = self.entries.iter().rposition(back).unwrap_or(0);
        let before = self.entries[..until].iter();
        before.filter_map(|filed| match &filed.entry {
            Entry::Candidate(candidate) => Some(candidate),
            _ => None,
        })
    }

    pub fn rounds(&self) -> impl DoubleEndedIterator<Item = &Round> {
        self.entries.iter().filter_map(|filed| match &filed.entry {
            Entry::Asked(round) => Some(round),
            _ => None,
        })
    }

    /// Each with its id.
    pub fn evidence(&self) -> impl Iterator<Item = (&str, &Evidence)> {
        self.entries.iter().filter_map(|filed| match &filed.entry {
            Entry::Evidence(evidence) => Some((filed.request.as_str(), evidence)),
            _ => None,
        })
    }

    /// The version that somebody worked on last, whose change this one has: itself, or the one from
    /// before Boki put it on a new base, however often that was.
    pub fn worked_on(&self, candidate: &str) -> Option<&Candidate> {
        let mut before = self.candidates().rev();
        before.find(|it| it.id == candidate).and_then(|it| {
            // Each one is of the version right before it. The same version can be there twice.
            let mut made = std::iter::once(it).chain(before);
            made.find(|it| !it.is_rebased())
        })
    }

    pub(super) fn known(&self, candidate: &str) -> Option<&Candidate> {
        self.candidates().find(|known| known.id == candidate)
    }

    /// Everyone who worked on it, also in the attempts before.
    pub(crate) fn implementers(&self, candidate: &str) -> Vec<&By> {
        let until = self.candidates().rev();
        let until = until.skip_while(|known| known.id != candidate);
        until.flat_map(|known| &known.implementers).collect()
    }

    /// The last one, and its place in `entries`.
    pub(super) fn accepted(&self) -> Option<(usize, &Filed, &Acceptance)> {
        let mut entries = self.entries.iter().enumerate().rev();
        entries.find_map(|(at, filed)| match &filed.entry {
            Entry::Accepted(accepted) => Some((at, filed, accepted)),
            _ => None,
        })
    }

    pub(super) fn seat(&self, id: &str) -> Option<(&Round, &Seat)> {
        self.rounds().find_map(|round| {
            let seat = round.seats.iter().find(|seat| seat.id == id)?;
            Some((round, seat))
        })
    }
}

/// What a request comes to.
enum Next {
    /// It is there already, under this id.
    There(String),
    Add(Box<Entry>),
}

fn next(record: &Record, asked: &Asked, facts: &Facts) -> Result<Next, TaskError> {
    let verdict = decide(record, facts);
    let allowed = |step| {
        if verdict.allows(step) {
            Ok(())
        } else {
            Err(TaskError::Refused("This can’t be done with this task now."))
        }
    };
    let current = |candidate: &str| match record.candidate() {
        Some(current) if current.id == candidate => Ok(()),
        _ => Err(TaskError::Stale),
    };
    // Not even for another target: what was said about it would be lost.
    let not_sent_back = |commit: &str| match record.sent_back().any(|old| old.commit == commit) {
        true => Err(TaskError::Refused(SAME_AGAIN)),
        false => Ok(()),
    };
    let entry = match asked {
        Asked::Host(HostStep::Report(evidence)) => return report(record, evidence, facts.now),
        Asked::Host(HostStep::Submit(submission)) => {
            let last = record
                .candidates()
                .next_back()
                .map(|candidate| &candidate.id);
            let made = Candidate::new(
                facts.repository.clone(),
                facts.task.brief.delivery.clone(),
                submission,
            )?;
            if submission.attempt != record.attempt() {
                return Err(TaskError::Stale);
            }
            if let Some(now) = record.candidate().filter(|now| now.id == made.id) {
                if now.implementers != made.implementers {
                    return Err(TaskError::Refused(
                        "This version is here already, and by someone else.",
                    ));
                }
                return Ok(Next::There(made.id));
            }
            if submission.replaces.as_ref() != last {
                return Err(TaskError::Stale);
            }
            let news = record.after(submission.told)?;
            if news.iter().any(|filed| filed.entry.blocks()) {
                return Err(TaskError::Stale);
            }
            not_sent_back(&made.commit)?;
            allowed(Step::Submit)?;
            Entry::Candidate(made)
        }
        Asked::Host(HostStep::Rebase(rebase)) => {
            let now = record.candidate().ok_or(TaskError::Stale)?;
            // Another window was faster.
            if now.base == rebase.base && now.is_of(&rebase.of) {
                return Ok(Next::There(now.id.clone()));
            }
            current(&rebase.of)?;
            if facts.tip.as_ref() != Some(&rebase.base) {
                return Err(TaskError::Refused(MOVED_AGAIN));
            }
            not_sent_back(&rebase.commit)?;
            allowed(Step::Rebase)?;
            let carried = rebase.same_patch.as_ref().and_then(|patch| {
                let reviews = carries(record, facts, now);
                (!reviews.is_empty()).then(|| Carried {
                    patch: patch.clone(),
                    reviews,
                })
            });
            Entry::Candidate(now.moved(rebase, carried)?)
        }
        Asked::Host(HostStep::Ask {
            candidate,
            since,
            seats,
        }) => {
            current(candidate)?;
            allowed(Step::AskReview)?;
            Entry::Asked(round(record, candidate, since.as_deref(), seats, facts)?)
        }
        Asked::User(step, seen) => {
            let (UserStep::Accept { candidate }
            | UserStep::SendBack { candidate, .. }
            | UserStep::Screenshot { candidate, .. }) = step;
            current(candidate)?;
            // What came in for another version changes nothing here, unless it has to change first.
            let news = record.after(seen.record)?;
            if seen.task != facts.task.revision
                || news
                    .iter()
                    .any(|filed| filed.entry.candidate() == candidate || filed.entry.blocks())
            {
                return Err(TaskError::Stale);
            }
            match step {
                UserStep::Screenshot {
                    candidate,
                    artifact,
                } => {
                    allowed(Step::Accept)?;
                    return report(
                        record,
                        &Evidence {
                            candidate: candidate.clone(),
                            by: By::User,
                            fact: Fact::Screenshot,
                            covers: "Desktop screenshot".into(),
                            limits: String::new(),
                            artifact: artifact.clone(),
                            at: facts.now,
                        },
                        facts.now,
                    );
                }
                UserStep::Accept { candidate } => {
                    allowed(Step::Accept)?;
                    let policy = facts.policy.as_ref().ok_or(TaskError::Stale)?;
                    Entry::Accepted(Acceptance {
                        candidate: candidate.clone(),
                        policy: policy.fingerprint(),
                        brief: facts.brief(),
                    })
                }
                UserStep::SendBack { candidate, reason } => {
                    allowed(Step::SendBack)?;
                    Entry::SentBack {
                        candidate: candidate.clone(),
                        reason: text(reason)?,
                        by: Sender::User,
                    }
                }
            }
        }
    };
    Ok(Next::Add(Box::new(entry)))
}

fn round(
    record: &Record,
    candidate: &str,
    since: Option<&str>,
    seats: &[Seat],
    facts: &Facts,
) -> Result<Round, TaskError> {
    let policy = facts.policy.as_ref().ok_or(TaskError::Stale)?;
    let (count, other_model) = policy.reviews().ok_or(TaskError::Stale)?;
    if seats.is_empty() || seats.len() > LIST_MAX {
        return Err(TaskError::Refused("Choose who should review this."));
    }
    let implementers = record.implementers(candidate);
    let rounds = Rounds::of(record);
    let mut busy = rounds.open(candidate);
    for seat in seats {
        word(&seat.id, ID_MAX)?;
        word(&seat.input, ID_MAX)?;
        // It has no run yet.
        let reviewer = Agent {
            id: seat.reviewer.clone(),
            run: seat.id.clone(),
            model: seat.model.clone(),
        };
        reviewer.check()?;
        match Relation::of(&reviewer, &implementers) {
            Relation::Implementer => {
                return Err(TaskError::Refused("This reviewer worked on the change."));
            }
            Relation::SameModel if other_model => {
                return Err(TaskError::Refused(
                    "This project wants a review by another model.",
                ));
            }
            // A model that is not known yet can still turn out to be another one.
            _ => {}
        }
        if busy.iter().any(|busy| busy.reviewer == seat.reviewer) {
            return Err(TaskError::Refused("This reviewer is already on it."));
        }
        if record.seat(&seat.id).is_some() || busy.iter().any(|busy| busy.id == seat.id) {
            return Err(TaskError::RequestReused);
        }
        busy.push(seat);
    }
    let brief = facts.brief();
    if let Some(since) = since {
        let candidate = record.known(candidate).ok_or(TaskError::Stale)?;
        if rounds.since(record, candidate, facts).as_deref() != Some(since) {
            return Err(TaskError::Stale);
        }
    }
    Ok(Round {
        candidate: candidate.to_owned(),
        since: since.map(str::to_owned),
        policy: policy.fingerprint(),
        incremental_policy: policy.incremental_policy(),
        brief,
        count,
        other_model,
        seats: seats.to_vec(),
    })
}

fn report(record: &Record, evidence: &Evidence, now: u64) -> Result<Next, TaskError> {
    evidence.check()?;
    if evidence.at > now {
        return Err(TaskError::Refused("This report is from a time to come."));
    }
    let current = record.candidate();
    let failure = match &evidence.fact {
        Fact::Check { outcome, .. } => {
            *outcome != Outcome::Passed
                && evidence.by == By::Boki
                && current.is_some_and(|now| now.id == evidence.candidate)
        }
        Fact::Review { .. } => evidence.blocks(),
        Fact::Screenshot => false,
    };
    if record.room() == Room::None || (record.room() == Room::ForFailures && !failure) {
        return Err(TaskError::Refused(RECORD_FULL));
    }
    if record.known(&evidence.candidate).is_none() {
        return Err(TaskError::Refused("Boki doesn’t know this version."));
    }
    if let Fact::Review {
        review, opinion, ..
    } = &evidence.fact
    {
        let seat = record.seat(review);
        let Some((_, seat)) = seat.filter(|(round, _)| round.candidate == evidence.candidate)
        else {
            return Err(TaskError::Refused("Nobody asked for this review."));
        };
        let its_own = matches!(&evidence.by, By::Agent(agent) if agent.id == seat.reviewer);
        if !its_own && *opinion != Opinion::Ended {
            return Err(TaskError::Refused(
                "Someone else was asked for this review.",
            ));
        }
        // One that was taken for gone can still answer, so that its findings are not lost.
        let answered = record.evidence().any(|(_, other)| {
            matches!(&other.fact, Fact::Review { review: its, opinion, .. }
                if its == review && *opinion != Opinion::Ended)
        });
        if answered {
            return Err(TaskError::Refused("This review already has an answer."));
        }
    }
    Ok(Next::Add(Box::new(Entry::Evidence(evidence.clone()))))
}

/// The rows of what is known about each task's work. Like [`super::TaskStore`] it is for the Host
/// alone, which has checked `hc`, GitHub and the project before it asks for anything here.
pub struct EvidenceStore {
    store: Arc<SqliteStore>,
    tenant: TenantId,
}

impl EvidenceStore {
    pub fn new(store: Arc<SqliteStore>, tenant: TenantId) -> Self {
        Self { store, tenant }
    }

    pub async fn record(&self, task: &str) -> Result<Record, TaskError> {
        let mut record = Record::default();
        let head = self.store.load_row(&self.tenant, HEADS, task).await?;
        if let Some(head) = head
            && read::<Head>(&head.value).is_none()
        {
            record.unread.push(task.to_owned());
        }
        for key in keys(&*self.store, &self.tenant, ENTRIES, TASK, task).await? {
            let row = self.store.load_row(&self.tenant, ENTRIES, &key).await?;
            let Some(row) = row else { continue };
            record.revision += 1;
            match read(&row.value) {
                Some(filed) => record.entries.push(filed),
                None => record.unread.push(key),
            }
        }
        Ok(record)
    }

    /// `request` is made by the caller for one intent about one task. Sending it again does nothing
    /// more and returns the same.
    pub async fn host(
        &self,
        request: &str,
        step: HostStep,
        facts: &Facts,
    ) -> Result<Kept, TaskError> {
        let input = digest(&step);
        self.add(request, Asked::Host(step), input, facts).await
    }

    /// Only for a press of the user in the window of Boki.
    pub async fn user(
        &self,
        request: &str,
        step: UserStep,
        seen: Seen,
        facts: &Facts,
    ) -> Result<Kept, TaskError> {
        let input = digest(&step);
        let asked = Asked::User(step, seen);
        self.add(request, asked, input, facts).await
    }

    async fn add(
        &self,
        request: &str,
        asked: Asked,
        input: String,
        facts: &Facts,
    ) -> Result<Kept, TaskError> {
        if request.is_empty()
            || request.len() > REQUEST_MAX
            || !request.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(TaskError::Refused("This request has no usable id."));
        }
        let task = &facts.task;
        for _ in 0..MAX_CAS_RETRIES {
            let record = self.record(&task.id).await?;
            if !record.unread.is_empty() {
                return Err(TaskError::OtherBoki);
            }
            let mut before = record.entries.iter().zip(1..);
            if let Some((known, revision)) = before.find(|(known, _)| known.request == request) {
                if known.input != input {
                    return Err(TaskError::RequestReused);
                }
                return Ok(Kept {
                    id: known.id().to_owned(),
                    revision,
                    new: false,
                });
            }
            // A late report is kept whatever became of the task. All else is about the task as it is.
            let mut checks = vec![];
            if !matches!(asked, Asked::Host(HostStep::Report(_))) {
                let row = self.store.load_row(&self.tenant, TASKS, &task.id).await?;
                if row.ok_or(TaskError::NoTask)?.revision != task.revision {
                    return Err(TaskError::Stale);
                }
                checks.push(unchanged(task));
            }
            let entry = match next(&record, &asked, facts)? {
                Next::Add(entry) => *entry,
                Next::There(id) => {
                    return Ok(Kept {
                        id,
                        revision: record.revision(),
                        new: false,
                    });
                }
            };
            let filed = Filed {
                request: request.to_owned(),
                input: input.clone(),
                at: facts.now,
                entry,
            };
            let rows = record.rows(&task.id, &filed)?;
            match write_rows(&*self.store, &self.tenant, checks, rows).await {
                Ok(()) => {
                    return Ok(Kept {
                        id: filed.id().to_owned(),
                        revision: record.revision + 1,
                        new: true,
                    });
                }
                // Somebody else was faster, so it decides again.
                Err(StoreError::Conflict) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(StoreError::Conflict.into())
    }
}

impl Filed {
    fn id(&self) -> &str {
        match &self.entry {
            Entry::Candidate(candidate) => &candidate.id,
            _ => &self.request,
        }
    }
}

fn unchanged(task: &Task) -> RowCheck {
    RowCheck {
        area: TASKS.into(),
        key: task.id.clone(),
        revision: task.revision,
    }
}

fn is_commit(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// An id or a reference: something, not too long, and on one line.
fn word(word: &str, max: usize) -> Result<(), TaskError> {
    if word.trim().is_empty() || word.len() > max || word.contains(char::is_control) {
        return Err(TaskError::Refused("A part of this report is missing."));
    }
    Ok(())
}

fn written(words: &str) -> Result<(), TaskError> {
    if words.trim().is_empty() {
        return Err(TaskError::Refused("A part of this report is missing."));
    }
    bounded(words)
}

/// These words are kept as they came, so nothing around them is left out of the count.
fn bounded(words: &str) -> Result<(), TaskError> {
    if words.chars().count() > TEXT_MAX {
        return Err(TaskError::Refused("A part of this report is too long."));
    }
    Ok(())
}

pub(super) fn digest<T: Serialize>(value: &T) -> String {
    let value = serde_json::to_vec(value).expect("these have no map and no fallible part");
    sha256_hex(&value)
}

/// None: another version of Boki wrote it.
fn read<T: DeserializeOwned>(row: &str) -> Option<T> {
    let Head { format } = serde_json::from_str(row).ok()?;
    if !is_readable(format) {
        return None;
    }
    serde_json::from_str(row).ok()
}
