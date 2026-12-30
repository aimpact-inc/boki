//! A version on its way into its branch on GitHub: a branch of Boki, a pull request from it, and the
//! merge. Each is a press of the user. What Boki is about to do is on record first, and what came of
//! it is only ever taken from what GitHub says afterwards.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use byok_store::runs::{RowCheck, RunStore as _, write_rows};
use byok_store::{StoreError, Versioned};
use serde::{Deserialize, Serialize};

use super::checkout;
use super::controller::{Controller, blocking};
use super::deliver::Shown;
use super::judge::now;
use crate::delivery::inspect::contains;
use crate::rows::json_change;
use crate::tasks::{
    Basis, BranchSeen, Candidate, Delivered, Gap, Method, PullSeen, PullStatus, Ready, Repository,
    Step, TaskError, Verdict, Wanted, decide,
};

/// One row per task.
const AREA: &str = "boki.pull_request";
/// The format of the rows that this build writes, and the newest one that it reads. Any new field or
/// state needs the next number.
const FORMAT: u32 = 1;
const TITLE_MAX: usize = 200;
const BODY_MAX: usize = 60_000;
/// GitHub merges while it is asked. One that it has not done by then was not done.
const MERGE_WITHIN: u64 = 60_000;
/// What a merge comes to can take a moment to be seen.
const LOOKS: usize = 3;
const LOOK_EVERY: Duration = Duration::from_secs(1);

const NOT_NOW: &str = "This can’t be done with this task now.";
const BUSY: &str = "Boki is still working on this pull request.";
const ELSEWHERE: &str =
    "The pull request of this task goes into another branch. Close it on GitHub first.";
const UNPUBLISHED: &str = "This version is based on commits that GitHub’s branch doesn’t have. Push those yourself first, then try again.";
const TAKEN: &str = "GitHub has a branch of that name with other commits. Boki leaves it as it is.";

/// The pull request of a task, for the last version that the user wanted in one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pull {
    pub repository: Repository,
    /// For its address. The number says which one it is.
    pub full_name: String,
    /// The branch of Boki.
    pub branch: String,
    pub base: String,
    /// The request of the acceptance that allows it.
    pub acceptance: String,
    pub candidate: String,
    pub commit: String,
    /// What Boki itself has put at the branch.
    pub placed: Option<String>,
    /// It was begun, and what came of it is not known yet.
    pub pending: Option<Pending>,
    /// What the last press did not do.
    pub failed: Option<Failed>,
    /// None: GitHub has none.
    pub seen: Option<PullSeen>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pending {
    Open { at: u64 },
    Merge { at: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failed {
    /// The version is not on GitHub.
    NotPushed,
    /// It is there, without a pull request.
    NotOpened,
    NotMerged,
}

/// How a version stands to its pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullWork {
    /// Boki talks to GitHub about it right now.
    pub working: bool,
    pub last: Option<Pull>,
    /// There is one that this Boki can't read, so nobody knows whether it was merged.
    pub unreadable: bool,
    pub may_open: bool,
    pub may_merge: bool,
}

/// What the user sends to GitHub beside the version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    pub title: String,
    pub body: String,
}

#[derive(Serialize, Deserialize)]
struct Row {
    format: u32,
    #[serde(flatten)]
    pull: Pull,
}

#[derive(Deserialize)]
struct Format {
    format: u32,
}

/// The tasks about which Boki talks to GitHub right now.
#[derive(Clone, Default)]
pub(super) struct Pulls(Arc<Mutex<HashSet<String>>>);

struct Busy(Pulls, String);

impl Drop for Busy {
    fn drop(&mut self) {
        let mut all = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.remove(&self.1);
    }
}

impl Pulls {
    fn enter(&self, task: &str) -> Result<Busy, TaskError> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !all.insert(task.to_owned()) {
            return Err(TaskError::Refused(BUSY));
        }
        Ok(Busy(self.clone(), task.to_owned()))
    }

    fn is_busy(&self, task: &str) -> bool {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.contains(task)
    }
}

impl Pull {
    fn wanted(&self) -> Wanted<'_> {
        let seen = self.seen.as_ref();
        Wanted {
            branch: &self.branch,
            base: &self.base,
            commit: &self.commit,
            // One that is over with other commits, or without a merge, makes room for another one.
            number: seen
                .filter(|it| match it.status {
                    PullStatus::Open => true,
                    PullStatus::Merged => it.head == self.commit,
                    PullStatus::Closed => false,
                })
                .map(|it| it.number),
        }
    }

    fn is(&self, status: PullStatus) -> bool {
        self.seen.as_ref().is_some_and(|it| it.status == status)
    }

    /// GitHub has brought in exactly this version.
    fn is_merged(&self) -> bool {
        let seen = self.seen.as_ref();
        self.is(PullStatus::Merged)
            && seen.is_some_and(|it| it.head == self.commit && it.base == self.base)
    }

    /// GitHub itself looks after the target while the pull request is open.
    fn holds_target(&self) -> bool {
        let gone = |gap: &Gap| matches!(gap, Gap::Behind | Gap::Conflict | Gap::OtherBase);
        self.is(PullStatus::Open)
            && self
                .seen
                .as_ref()
                .is_some_and(|it| !it.gaps.iter().any(gone))
    }

    /// `answered`: GitHub has said what it did about the merge.
    fn learn(&mut self, saw: BranchSeen, answered: bool, now: u64) {
        let there = saw.tip.as_ref() == Some(&self.commit);
        if there {
            self.placed = Some(self.commit.clone());
        }
        self.seen = saw.pull;
        let mut open = false;
        match self.pending {
            None => {}
            // To do it again is safe at every point, so there is nothing to wait for.
            Some(Pending::Open { .. }) => {
                self.pending = None;
                open = true;
            }
            Some(Pending::Merge { at }) => {
                if self.is(PullStatus::Merged) {
                    self.pending = None;
                } else if answered || now.saturating_sub(at) > MERGE_WITHIN {
                    self.pending = None;
                    self.failed = Some(Failed::NotMerged);
                }
            }
        }
        let seen = self.seen.as_ref();
        let is_up =
            seen.is_some_and(|it| it.status != PullStatus::Closed && it.head == self.commit);
        // What was true after the press can be over by now, also through somebody else.
        self.failed = match self.failed {
            _ if is_up && !matches!(self.failed, Some(Failed::NotMerged)) => None,
            Some(Failed::NotMerged) => self.failed.filter(|_| self.is(PullStatus::Open)),
            None if !open => None,
            // GitHub can take a moment to show the new version in one that is open.
            _ if there && self.is(PullStatus::Open) => None,
            _ if there => Some(Failed::NotOpened),
            _ => Some(Failed::NotPushed),
        };
    }
}

impl Words {
    fn checked(self) -> Result<Self, TaskError> {
        let title = self.title.trim();
        if title.is_empty() || title.chars().any(char::is_control) {
            return Err(TaskError::Refused("Give the pull request a title."));
        }
        if title.chars().count() > TITLE_MAX || self.body.chars().count() > BODY_MAX {
            return Err(TaskError::Refused("Make the text shorter."));
        }
        Ok(Self {
            title: title.to_owned(),
            body: self.body.trim().to_owned(),
        })
    }
}

/// No part of the task's words: a branch can be seen by others.
fn branch(task: &str) -> Result<String, TaskError> {
    let id = task.strip_prefix("task-").unwrap_or(task);
    let id = id.get(..12).filter(|id| {
        id.bytes()
            .all(|it| it.is_ascii_lowercase() || it.is_ascii_digit())
    });
    Ok(format!("boki/{}", id.ok_or(TaskError::Refused(NOT_NOW))?))
}

/// The version that the user has accepted, and the request of that, as long as it holds.
fn accepted(verdict: &Verdict) -> Option<(&Candidate, &str)> {
    let version = verdict.candidate.as_ref()?;
    let accepted = verdict.accepted.as_ref()?;
    let holds = accepted.lapsed.is_none() && accepted.candidate == version.id;
    (holds && verdict.allows(Step::Deliver)).then_some((version, accepted.request.as_str()))
}

fn permitted(basis: &Basis) -> Option<&str> {
    let branch = basis.task.brief.delivery.as_deref()?;
    let rules = basis.rules.get()?;
    rules.permits_pull(branch).then_some(branch)
}

impl Controller {
    /// An error of the store is one. A row of another format isn't, see [`PullWork::unreadable`].
    async fn pull(&self, task: &str) -> Result<Option<Versioned<Pull>>, TaskError> {
        let Some(row) = self.db.load_row(&self.tenant, AREA, task).await? else {
            return Ok(None);
        };
        let broken = |error: serde_json::Error| StoreError::Backend(error.into());
        let Format { format } = serde_json::from_str(&row.value).map_err(broken)?;
        if format != FORMAT {
            return Err(TaskError::NeedsNewerBoki);
        }
        let read: Row = serde_json::from_str(&row.value).map_err(broken)?;
        Ok(Some(Versioned {
            revision: row.revision,
            value: read.pull,
        }))
    }

    /// Fails when anybody else has written it, or one of the rows of `checks`, since. So nobody has to
    /// keep others out while GitHub is asked, only while an intent is saved.
    async fn keep_pull(
        &self,
        task: &str,
        pull: Pull,
        before: Option<u64>,
        checks: Vec<RowCheck>,
    ) -> Result<Versioned<Pull>, TaskError> {
        let row = Row {
            format: FORMAT,
            pull,
        };
        let change = json_change(AREA, task.into(), before, &row, vec![])?;
        match write_rows(&*self.db, &self.tenant, checks, vec![change]).await {
            Ok(()) => Ok(Versioned {
                revision: before.unwrap_or(0) + 1,
                value: row.pull,
            }),
            Err(StoreError::Conflict) => Err(TaskError::Stale),
            Err(error) => Err(error.into()),
        }
    }

    /// Whether GitHub has merged the version, and whether GitHub is the one that says where the
    /// version stands to its target, because it is in an open pull request.
    pub(super) async fn at_github(
        &self,
        basis: &Basis,
        version: &Candidate,
    ) -> Result<(Delivered, bool), TaskError> {
        let pull = match self.pull(&basis.task.id).await {
            Ok(Some(pull)) => pull.value,
            Ok(None) => return Ok((Delivered::No, false)),
            Err(TaskError::NeedsNewerBoki) => return Ok((Delivered::Unsettled, false)),
            Err(error) => return Err(error),
        };
        let is_its = pull.commit == version.commit && pull.candidate == version.id;
        Ok(match pull.pending {
            _ if !is_its => (Delivered::No, false),
            Some(Pending::Merge { .. }) => (Delivered::Unsettled, false),
            _ if pull.is_merged() => (Delivered::Yes, false),
            _ => (Delivered::No, pull.holds_target()),
        })
    }

    /// None: the project wants no pull request here, and there is none.
    pub(super) async fn pull_work(
        &self,
        basis: &Basis,
        verdict: &Verdict,
    ) -> Result<Option<PullWork>, TaskError> {
        let task = &basis.task.id;
        let mut work = PullWork {
            working: self.pulls.is_busy(task),
            ..PullWork::default()
        };
        match self.pull(task).await {
            Ok(pull) => work.last = pull.map(|it| it.value),
            Err(TaskError::NeedsNewerBoki) => {
                work.unreadable = true;
                return Ok(Some(work));
            }
            Err(error) => return Err(error),
        }
        let wanted = permitted(basis).is_some() && verdict.candidate.is_some();
        if !wanted && work.last.is_none() {
            return Ok(None);
        }
        let last = work.last.as_ref();
        if let Some((version, _)) = accepted(verdict).filter(|_| wanted)
            && !work.working
            && last.is_none_or(|it| it.pending.is_none())
        {
            let its = last.filter(|it| it.commit == version.commit);
            let open = its.filter(|it| it.is(PullStatus::Open));
            let seen = open.and_then(|it| it.seen.as_ref());
            work.may_merge = seen.is_some_and(|it| it.gaps.is_empty());
            work.may_open = seen.is_none_or(|it| it.head != version.commit);
        }
        Ok(Some(work))
    }

    /// Asks GitHub, and keeps what it says.
    async fn learn(
        &self,
        ready: &Ready,
        basis: &Basis,
        mut pull: Versioned<Pull>,
        answered: bool,
    ) -> Result<Versioned<Pull>, TaskError> {
        let wanted = pull.value.wanted();
        let asked = self
            .tasks
            .dependencies()
            .branch(ready, &basis.project, &wanted, now());
        let saw = asked.await?;
        pull.value.learn(saw, answered, now());
        self.keep_pull(&basis.task.id, pull.value, Some(pull.revision), vec![])
            .await
    }

    /// The account, the project and the pull request that a press is about.
    /// And where GitHub has the target.
    async fn verified(&self, task: &str) -> Result<(Basis, Ready, String), TaskError> {
        let (_, project, ready, github) = self.tasks.verified_task(task).await?;
        let basis = self.tasks.basis(task).await?;
        if project.revision != basis.project.revision {
            return Err(TaskError::Stale);
        }
        Ok((basis, ready, github))
    }

    /// Looks again. It changes nothing on GitHub, and works also when the target is gone there.
    pub(super) async fn check_pull(&self, task: &str) -> Result<(), TaskError> {
        let _busy = self.pulls.enter(task)?;
        let ready = self.tasks.dependencies().require().await?;
        let basis = self.tasks.basis(task).await?;
        let pull = self.pull(task).await?.ok_or(TaskError::Refused(NOT_NOW))?;
        self.learn(&ready, &basis, pull, false).await?;
        Ok(())
    }

    /// For when nobody can ask GitHub any more. The next press looks there first all the same.
    pub(super) async fn give_up_pull(&self, task: &str) -> Result<(), TaskError> {
        let _busy = self.pulls.enter(task)?;
        let mut pull = self.pull(task).await?.ok_or(TaskError::Refused(NOT_NOW))?;
        if pull.value.pending.take().is_none() {
            return Err(TaskError::Refused(NOT_NOW));
        }
        pull.value.seen = None;
        self.keep_pull(task, pull.value, Some(pull.revision), vec![])
            .await?;
        Ok(())
    }

    /// Whether GitHub has all that the version is based on. The rest of it is what the user accepted.
    async fn is_based_on(
        &self,
        basis: &Basis,
        version: &Candidate,
        github: String,
    ) -> Result<bool, TaskError> {
        let (tools, project) = (self.tools(), basis.project.clone());
        let base = version.base.clone();
        blocking(move || {
            let git = checkout::git(&tools, &project, None)?;
            Ok(contains(&git, project.root.as_ref(), &github, &base)?)
        })
        .await
    }

    /// Puts the accepted version at the branch of Boki, and opens a pull request from it. One that is
    /// open already gets the version, and keeps its words.
    pub(super) async fn open_pull(
        self: &Arc<Self>,
        task: &str,
        candidate: &str,
        shown: Shown,
        (number, words): (Option<i32>, Words),
    ) -> Result<(), TaskError> {
        let words = words.checked()?;
        let busy = self.pulls.enter(task)?;
        let (basis, ready, github) = self.verified(task).await?;
        if !shown.is_of(&basis) || shown.seen.record != basis.record.revision() {
            return Err(TaskError::Stale);
        }
        let facts = self.verified_facts(&basis).await?;
        let verdict = decide(&basis.record, &facts);
        let base = permitted(&basis).ok_or(TaskError::Refused(NOT_NOW))?;
        let (version, acceptance) = accepted(&verdict)
            .filter(|(version, _)| version.id == candidate)
            .ok_or(TaskError::Refused(NOT_NOW))?;
        let binding = basis.project.binding.as_ref();
        let binding = binding.ok_or(TaskError::BindingChanged)?;
        if !self.is_based_on(&basis, version, github).await? {
            return Err(TaskError::Refused(UNPUBLISHED));
        }
        let mut before = self.pull(task).await?;
        if before.as_ref().is_some_and(|it| it.value.pending.is_some()) {
            return Err(TaskError::Refused(BUSY));
        }
        // The user has seen one that is open, or none. What is there now decides what a press may do.
        if let Some(known) = before.take_if(|it| it.value.is(PullStatus::Open)) {
            before = Some(self.learn(&ready, &basis, known, false).await?);
        }
        let open = before.as_ref().filter(|it| it.value.is(PullStatus::Open));
        let open = open.and_then(|it| it.value.seen.clone());
        if open.as_ref().is_some_and(|it| it.base != base) {
            return Err(TaskError::Refused(ELSEWHERE));
        }
        if open.as_ref().map(|it| it.number) != number {
            return Err(TaskError::Stale);
        }
        let revision = before.as_ref().map(|it| it.revision);
        let mut pull = Pull {
            repository: version.repository.clone(),
            full_name: binding.full_name.clone(),
            branch: branch(task)?,
            base: base.to_owned(),
            acceptance: acceptance.to_owned(),
            candidate: version.id.clone(),
            commit: version.commit.clone(),
            placed: before.and_then(|it| it.value.placed),
            pending: Some(Pending::Open { at: now() }),
            failed: None,
            seen: open,
        };
        let wanted = pull.wanted();
        let deps = self.tasks.dependencies();
        let saw = deps.branch(&ready, &basis.project, &wanted, now()).await?;
        let known = [Some(&pull.commit), pull.placed.as_ref()];
        if saw.tip.is_some() && !known.contains(&saw.tip.as_ref()) {
            return Err(TaskError::Refused(TAKEN));
        }
        let is_over = |it: &PullSeen| it.status != PullStatus::Open;
        if number.is_some() && saw.pull.as_ref().is_none_or(is_over) {
            return Err(TaskError::Stale);
        }
        let is_done = saw.pull.as_ref().is_some_and(is_over);
        if is_done {
            pull.pending = None;
        }
        pull.seen = saw.pull.clone();
        let guard = self.gate.lock().await;
        let kept = self
            .keep_pull(task, pull, revision, basis.checks()?)
            .await?;
        drop(guard);
        // GitHub has merged this very version before, and Boki didn't know.
        if is_done {
            return Ok(());
        }
        let this = self.clone();
        let done = tokio::spawn(async move {
            let _busy = busy;
            let (deps, project) = (this.tasks.dependencies(), &basis.project);
            let wanted = kept.value.wanted();
            if saw.tip.as_ref() != Some(&kept.value.commit) {
                // Whether it arrived is for GitHub to say.
                let before = saw.tip.as_deref();
                let _ = deps.push(&ready, project, &wanted, before).await;
            }
            let saw = deps.branch(&ready, project, &wanted, now()).await?;
            let there = saw.tip.as_ref() == Some(&kept.value.commit);
            if there && saw.pull.is_none() && number.is_none() {
                let words = (words.title.as_str(), words.body.as_str());
                let _ = deps.open_pull(&ready, project, &wanted, words).await;
            }
            // GitHub can have the branch a moment before its pull request shows that.
            for _ in 1..LOOKS {
                let saw = deps.branch(&ready, project, &wanted, now()).await?;
                let there = saw.tip.as_ref() == Some(&kept.value.commit);
                if !there || saw.pull.is_none_or(|it| it.head == kept.value.commit) {
                    break;
                }
                tokio::time::sleep(LOOK_EVERY).await;
            }
            this.learn(&ready, &basis, kept, true).await.map(drop)
        });
        done.await.map_err(super::controller::error)?
    }

    /// Has GitHub bring in the version, if nothing is in the way there either.
    pub(super) async fn merge_pull(
        self: &Arc<Self>,
        task: &str,
        candidate: &str,
        shown: Shown,
        (number, method): (i32, Method),
    ) -> Result<(), TaskError> {
        let busy = self.pulls.enter(task)?;
        let (basis, ready, _) = self.verified(task).await?;
        if !shown.is_of(&basis) || shown.seen.record != basis.record.revision() {
            return Err(TaskError::Stale);
        }
        let pull = self.pull(task).await?.ok_or(TaskError::Refused(NOT_NOW))?;
        if permitted(&basis) != Some(&pull.value.base) || pull.value.pending.is_some() {
            return Err(TaskError::Refused(NOT_NOW));
        }
        // First, because it says where the version stands to its target.
        let mut pull = self.learn(&ready, &basis, pull, false).await?;
        let facts = self.facts(&basis).await?;
        let verdict = decide(&basis.record, &facts);
        let (version, _) = accepted(&verdict)
            .filter(|(version, _)| version.id == candidate)
            .ok_or(TaskError::Refused(NOT_NOW))?;
        let seen = pull.value.seen.clone();
        let seen = seen.filter(|it| {
            it.status == PullStatus::Open
                && it.gaps.is_empty()
                && it.head == version.commit
                && (it.number, it.method) == (number, method)
        });
        let seen = seen.ok_or(TaskError::Stale)?;
        pull.value.pending = Some(Pending::Merge { at: now() });
        pull.value.failed = None;
        let guard = self.gate.lock().await;
        let kept = self
            .keep_pull(task, pull.value, Some(pull.revision), basis.checks()?)
            .await?;
        drop(guard);
        let this = self.clone();
        let done = tokio::spawn(async move {
            let _busy = busy;
            let deps = this.tasks.dependencies();
            let answer = deps.merge_pull(&ready, &basis.project, &seen).await;
            let took = answer.as_ref().is_ok_and(|it| (200..300).contains(it));
            let mut kept = kept;
            for look in 1..=LOOKS {
                // Only a refusal is an answer. A yes that doesn't show yet is none, and neither is an
                // error of GitHub's own: the merge can go on behind it.
                let refused = answer
                    .as_ref()
                    .is_ok_and(|it| (400..500).contains(it) && *it != 408);
                kept = this.learn(&ready, &basis, kept, refused).await?;
                if !took || kept.value.pending.is_none() || look == LOOKS {
                    break;
                }
                tokio::time::sleep(LOOK_EVERY).await;
            }
            Ok(())
        });
        done.await.map_err(super::controller::error)?
    }

    /// Whether nobody knows yet what came of a merge on GitHub.
    pub(super) async fn is_unsettled_at_github(&self, task: &str) -> Result<bool, TaskError> {
        let pull = self.pull(task).await?;
        let merging =
            |it: &Versioned<Pull>| matches!(it.value.pending, Some(Pending::Merge { .. }));
        Ok(self.pulls.is_busy(task) || pull.is_some_and(|it| merging(&it)))
    }
}
