//! Accepting a version, and bringing it into its local branch. [`crate::delivery`] writes; this
//! decides whether it may, and keeps everything else away from the task meanwhile.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use byok_kernel::TenantId;
use byok_platform::login_shell;
use byok_store::SqliteStore;
use tokio::sync::OnceCell;

use super::checkout;
use super::checks::Environment;
use super::controller::{Controller, blocking, error};
use super::judge::now;
use crate::delivery::{
    self, Aim, Checkout, Close, Deliveries, Delivery, DeliveryError, Keep, Order, Outcome, Place,
    Preview,
};
use crate::tasks::{
    Acceptance, Basis, Delivered, Entry, Facts, Record, Seen, Stage, Step, Task, TaskAction,
    TaskChange, TaskError, TaskState, TaskStore, UserStep, Verdict, decide,
};

const MERGING: &str = "Boki is still merging this version.";

const SHELL_WITHIN: Duration = Duration::from_secs(20);
const END_WITHIN: Duration = Duration::from_secs(30);
const LOOK_EVERY: Duration = Duration::from_millis(50);

/// The revisions of everything that the verdict in front of the user came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub seen: Seen,
    pub project: u64,
    /// 0: there were none.
    pub rules: u64,
}

/// What the [`Preview`] in front of the user said about the branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merge {
    /// Made for one press.
    pub request: String,
    /// [`Preview::now`].
    pub expected: String,
    /// [`Preview::place`].
    pub place: Option<Place>,
}

/// How a version stands to its branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Handover {
    /// It is being written right now.
    pub merging: bool,
    /// The last delivery of the last acceptance.
    pub last: Option<Delivery>,
    /// There is one that this Boki can't read, so nobody knows whether it was delivered.
    pub unreadable: bool,
    /// The task whose delivery to the same branch has to be settled first.
    pub waits_for: Option<Box<Task>>,
    /// What a merge would do now. Only while the version can be accepted or merged.
    pub preview: Option<Preview>,
    /// The preview was needed, and Git gave no answer.
    pub unseen: bool,
    pub leftover: Option<Leftover>,
}

/// The working copy of a delivered version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Leftover {
    /// Boki is looking whether it can go.
    Checking,
    Removed,
    Kept {
        folder: String,
        reasons: Vec<Keep>,
    },
}

/// The deliveries of this Host.
pub(super) struct Handing {
    store: Arc<SqliteStore>,
    tenant: TenantId,
    /// In place of the one of the login shell.
    environment: Option<Environment>,
    /// Only reads what is on record. It has no environment, and so no Git either: nobody has to wait
    /// for the login shell to see what was delivered.
    records: Deliveries,
    ready: OnceCell<Deliveries>,
    /// Everything that an earlier Boki left was looked at.
    settled: OnceCell<()>,
    /// The tasks whose version goes into its branch right now.
    merging: Arc<Mutex<HashSet<String>>>,
    closed: AtomicBool,
}

struct Merging(Arc<Mutex<HashSet<String>>>, String);

impl Drop for Merging {
    fn drop(&mut self) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.remove(&self.1);
    }
}

impl From<DeliveryError> for TaskError {
    fn from(error: DeliveryError) -> Self {
        match error {
            DeliveryError::Refused(why) => Self::Refused(why),
            DeliveryError::RequestReused => Self::RequestReused,
            DeliveryError::NeedsNewerBoki => Self::NeedsNewerBoki,
            DeliveryError::Store(error) => Self::Store(error),
            other => Self::Execution(other.to_string()),
        }
    }
}

impl Handing {
    pub fn new(tasks: &TaskStore, environment: Option<Environment>) -> Self {
        let (store, tenant) = (tasks.store.clone(), tasks.tenant.clone());
        let nothing: [(OsString, OsString); 0] = [];
        Self {
            records: Deliveries::new(store.clone(), tenant.clone(), nothing),
            store,
            tenant,
            environment,
            ready: OnceCell::new(),
            settled: OnceCell::new(),
            merging: Arc::default(),
            closed: AtomicBool::new(false),
        }
    }

    async fn ready(&self) -> Result<&Deliveries, TaskError> {
        let open = async || {
            let environment = match self.environment.clone() {
                Some(environment) => environment,
                None => {
                    let none = TaskError::Refused("The login shell gave no environment.");
                    blocking(|| login_shell::environment(SHELL_WITHIN).map_err(|_| none)).await?
                }
            };
            let (store, tenant) = (self.store.clone(), self.tenant.clone());
            Ok(Deliveries::new(store, tenant, environment))
        };
        self.ready.get_or_try_init(open).await
    }

    /// Knows which ones run once there is one that can run any.
    fn records(&self) -> &Deliveries {
        self.ready.get().unwrap_or(&self.records)
    }

    fn enter(&self, task: &str) -> Option<Merging> {
        let mut all = self.merging.lock().unwrap_or_else(PoisonError::into_inner);
        if self.closed.load(Ordering::SeqCst) || !all.insert(task.to_owned()) {
            return None;
        }
        Some(Merging(self.merging.clone(), task.to_owned()))
    }

    fn count(&self) -> usize {
        let all = self.merging.lock().unwrap_or_else(PoisonError::into_inner);
        all.len()
    }
}

/// The last acceptance, with the request that made it.
fn accepted(record: &Record) -> Option<(&str, &Acceptance)> {
    record
        .entries
        .iter()
        .rev()
        .find_map(|filed| match &filed.entry {
            Entry::Accepted(accepted) => Some((filed.request.as_str(), accepted)),
            _ => None,
        })
}

fn aim(basis: &Basis, expected: &str, commit: &str) -> Option<Aim> {
    let branch = basis.task.brief.delivery.as_ref()?;
    Some(Aim {
        root: basis.project.root.clone(),
        common_dir: basis.project.common_dir.clone(),
        target: format!("refs/heads/{branch}"),
        expected: expected.to_owned(),
        candidate: commit.to_owned(),
    })
}

/// The deliveries of the last acceptance.
#[derive(Default)]
struct Past {
    all: Vec<Delivery>,
    unreadable: bool,
}

impl Past {
    fn state(&self) -> Delivered {
        let unsettled = |it: &Delivery| !it.outcome.is_settled();
        if self.unreadable || self.all.iter().any(unsettled) {
            Delivered::Unsettled
        } else if self.is_done() {
            Delivered::Yes
        } else {
            Delivered::No
        }
    }

    fn is_done(&self) -> bool {
        let mut all = self.all.iter();
        all.any(|it| matches!(it.outcome, Outcome::Delivered { .. }))
    }
}

impl Controller {
    pub(super) fn is_merging(&self, task: &str) -> bool {
        let all = self.handing.merging.lock();
        all.unwrap_or_else(PoisonError::into_inner).contains(task)
    }

    async fn past(&self, basis: &Basis) -> Result<Past, TaskError> {
        let Some((request, _)) = accepted(&basis.record) else {
            return Ok(Past::default());
        };
        let listed = self.handing.records().of(request).await?;
        // A request is only one of its task.
        let mine = listed.deliveries.into_iter();
        Ok(Past {
            all: mine.filter(|it| it.task == basis.task.id).collect(),
            unreadable: !listed.newer.is_empty() || !listed.damaged.is_empty(),
        })
    }

    /// `tip` is where the branch is now.
    pub(super) async fn facts_at(
        &self,
        basis: &Basis,
        tip: Option<String>,
    ) -> Result<Facts, TaskError> {
        let mut facts = basis.facts(tip, now())?;
        let Some(version) = basis.record.candidate() else {
            return Ok(facts);
        };
        if accepted(&basis.record).is_some_and(|(_, it)| it.candidate == version.id) {
            facts.delivered = self.past(basis).await?.state();
        }
        // Someone merged it by hand and went on from there.
        if facts.delivered == Delivered::No
            && let Some(tip) = &facts.tip
            && *tip != version.base
            && *tip != version.commit
        {
            let (tools, project) = (self.tools(), basis.project.clone());
            let (tip, commit) = (tip.clone(), version.commit.clone());
            let has_it = blocking(move || {
                let git = checkout::git(&tools, &project, None)?;
                let root = Path::new(&project.root);
                Ok(delivery::inspect::contains(&git, root, &tip, &commit)?)
            });
            if has_it.await.unwrap_or(false) {
                facts.tip = Some(version.commit.clone());
            }
        }
        Ok(facts)
    }

    pub(super) async fn handover(
        &self,
        basis: &Basis,
        facts: &Facts,
        verdict: &Verdict,
    ) -> Result<Option<Handover>, TaskError> {
        let Some(version) = verdict.candidate.as_ref().filter(|it| it.target.is_some()) else {
            return Ok(None);
        };
        let past = self.past(basis).await?;
        // A merge has begun or ended since the verdict, and the next look has both.
        let is_accepted = accepted(&basis.record).is_some_and(|(_, it)| it.candidate == version.id);
        let changed = is_accepted && past.state() != facts.delivered;
        let done = past.is_done();
        let last = past.all.into_iter().next_back();
        let mut handover = Handover {
            merging: self.is_merging(&basis.task.id)
                || changed
                || last.as_ref().is_some_and(|it| it.running),
            unreadable: past.unreadable,
            ..Handover::default()
        };
        if done && let Some(checkout) = last.as_ref().and_then(|it| it.checkout.as_ref()) {
            handover.leftover = Some(self.leftover(&basis.task.id, checkout).await?);
        }
        handover.last = last;
        let wanted = matches!(verdict.stage, Stage::ToAccept | Stage::ToDeliver)
            && facts.delivered == Delivered::No
            && basis.task.state == TaskState::Todo;
        if !wanted || handover.merging {
            return Ok(Some(handover));
        }
        let Some(aim) = aim(basis, &version.base, &version.commit) else {
            return Ok(Some(handover));
        };
        handover.waits_for = self.ahead(&aim).await?;
        let preview = match self.handing.ready().await {
            Ok(deliveries) => deliveries.preview(aim).await.ok(),
            Err(_) => None,
        };
        handover.unseen = preview.is_none();
        handover.preview = preview;
        Ok(Some(handover))
    }

    /// Of the unsettled deliveries to the same branch, the task.
    async fn ahead(&self, aim: &Aim) -> Result<Option<Box<Task>>, TaskError> {
        let open = self.handing.records().unsettled().await?.deliveries;
        let same =
            |it: &Delivery| it.aim.common_dir == aim.common_dir && it.aim.target == aim.target;
        let Some(open) = open.into_iter().find(same) else {
            return Ok(None);
        };
        Ok(self.tasks.task(&open.task).await.ok().map(Box::new))
    }

    async fn leftover(&self, task: &str, checkout: &Checkout) -> Result<Leftover, TaskError> {
        if self.is_live(task) {
            return Ok(Leftover::Checking);
        }
        if !Path::new(&checkout.folder).exists() {
            return Ok(Leftover::Removed);
        }
        let left = self.handing.records().left(&checkout.id).await?;
        Ok(Leftover::Kept {
            folder: checkout.folder.clone(),
            reasons: left.map_or_else(|| vec![Keep::NotChecked], |it| it.reasons),
        })
    }

    pub(super) async fn refuse_while_merging(&self, action: &TaskAction) -> Result<(), TaskError> {
        let refused = match action {
            TaskAction::Change {
                change: TaskChange::Move { .. },
                ..
            } => false,
            TaskAction::Change { task, .. } => {
                let open = self.handing.records().unsettled().await?.deliveries;
                self.is_merging(task) || open.iter().any(|it| it.task == *task)
            }
            TaskAction::Rebind { .. } => self.handing.count() > 0,
            _ => false,
        };
        if refused {
            return Err(TaskError::Refused(
                "First find out what came of the merge of this task.",
            ));
        }
        Ok(())
    }

    /// Accepts the version when there is a request for that, and then merges it when the user asked
    /// for that. An acceptance stays, whatever comes of the merge.
    pub(super) async fn hand_over(
        self: &Arc<Self>,
        task: &str,
        candidate: String,
        shown: Shown,
        accept: Option<String>,
        merge: Option<Merge>,
    ) -> Result<(), TaskError> {
        if merge.is_some() {
            self.settle_left().await?;
        }
        self.tasks.verified_task(task).await?;
        let guard = self.gate.lock().await;
        let basis = self.tasks.basis(task).await?;
        let known = accept.as_ref().is_some_and(|request| {
            let mut entries = basis.record.entries.iter();
            entries.any(|filed| filed.request == *request)
        });
        let mut record = shown.seen.record;
        if let Some(request) = &accept {
            if !known && !shown.is_of(&basis) {
                return Err(TaskError::Stale);
            }
            let step = UserStep::Accept {
                candidate: candidate.clone(),
            };
            let facts = self.facts(&basis).await?;
            let store = self.tasks.evidence();
            record = store
                .user(request, step, shown.seen, &facts)
                .await?
                .revision;
        }
        let Some(merge) = merge else {
            return Ok(());
        };
        let begun = self.begin_merge(task, &candidate, (shown, record), merge);
        let begun = begun.await;
        // The write goes on without it.
        drop(guard);
        let merged = match begun {
            Ok(Some((order, checks, merging))) => self.write(order, checks, merging).await,
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        merged.map_err(|error| {
            if accept.is_some() {
                TaskError::Execution(format!("Accepted, but not merged. {error}"))
            } else {
                error
            }
        })
    }

    /// With the gate. None: this press was made before.
    async fn begin_merge(
        &self,
        task: &str,
        candidate: &str,
        (shown, record): (Shown, u64),
        merge: Merge,
    ) -> Result<Option<(Order, Vec<byok_store::runs::RowCheck>, Merging)>, TaskError> {
        // Again, because the acceptance is in it now.
        let basis = self.tasks.basis(task).await?;
        let facts = self.facts(&basis).await?;
        let past = self.past(&basis).await?;
        if past.all.iter().any(|it| it.request == merge.request) {
            return Ok(None);
        }
        if !shown.is_of(&basis) || basis.record.revision() != record {
            return Err(TaskError::Stale);
        }
        let verdict = decide(&basis.record, &facts);
        let version = verdict.candidate.as_ref().filter(|it| it.id == candidate);
        let version = version.ok_or(TaskError::Stale)?;
        let accepted = verdict.accepted.as_ref();
        let accepted = accepted.filter(|it| it.lapsed.is_none() && it.candidate == candidate);
        // The branch has it already. Then a delivery is only noted, because nothing that has the
        // version can be moved forward to it.
        let is_there = facts.tip.as_ref() == Some(&version.commit)
            && facts.delivered == Delivered::No
            && basis.task.state == TaskState::Todo
            && verdict.missing.is_empty();
        let may = if is_there {
            merge.expected != version.base
        } else {
            verdict.allows(Step::Deliver) && merge.expected == version.base
        };
        let (Some(accepted), true) = (accepted, may) else {
            return Err(TaskError::Refused("This can’t be done with this task now."));
        };
        let run = self.load(task).await?.filter(|run| {
            let made = run.made.as_ref();
            made.is_some_and(|made| made.commit == version.commit)
        });
        let aim = aim(&basis, &merge.expected, &version.commit).ok_or(TaskError::Stale)?;
        let order = Order {
            request: merge.request,
            task: task.to_owned(),
            acceptance: accepted.request.clone(),
            repository: delivery::Repository {
                host: version.repository.host.clone(),
                id: version.repository.id,
            },
            aim,
            place: merge.place,
            checkout: run.map(|run| Checkout {
                id: run.report.thread,
                folder: run.report.checkout,
            }),
        };
        let checks = basis.checks()?;
        let merging = self.handing.enter(task);
        let merging = merging.ok_or(TaskError::Refused(MERGING))?;
        Ok(Some((order, checks, merging)))
    }

    /// Goes on when the caller stops waiting.
    async fn write(
        self: &Arc<Self>,
        order: Order,
        checks: Vec<byok_store::runs::RowCheck>,
        merging: Merging,
    ) -> Result<(), TaskError> {
        let this = self.clone();
        let done = tokio::spawn(async move {
            let _merging = merging;
            let deliveries = this.handing.ready().await?;
            let delivery = deliveries.deliver(order, checks, now()).await?;
            this.clear_after(&delivery);
            Ok(())
        });
        done.await.map_err(error)?
    }

    /// What an earlier Boki left, one after the other. A new delivery waits for it.
    pub(super) async fn settle_left(self: &Arc<Self>) -> Result<(), TaskError> {
        let settle = async || {
            let left = self.handing.records().unsettled().await?.deliveries;
            let mut all = Ok(());
            for delivery in left {
                if let Err(error) = self.look_back(&delivery.request, false).await {
                    all = Err(error);
                }
            }
            all
        };
        let settled = self.handing.settled.get_or_try_init(settle);
        settled.await.map(|_| ())
    }

    /// `close`: when nobody can tell even now, that is the end of it.
    async fn look_back(self: &Arc<Self>, request: &str, close: bool) -> Result<(), TaskError> {
        let deliveries = self.handing.ready().await?;
        let delivery = if close {
            let request = request.to_owned();
            deliveries.close(Close { request }, now()).await?
        } else {
            deliveries.reconcile(request, now()).await?
        };
        self.clear_after(&delivery);
        Ok(())
    }

    pub(super) async fn settle(
        self: &Arc<Self>,
        task: &str,
        request: &str,
        close: bool,
    ) -> Result<(), TaskError> {
        let past = self.past(&self.tasks.basis(task).await?).await?;
        if !past.all.iter().any(|it| it.request == request) {
            return Err(TaskError::Stale);
        }
        self.look_back(request, close).await
    }

    // --- The working copy of the version ---

    fn clear_after(self: &Arc<Self>, delivery: &Delivery) {
        if !matches!(delivery.outcome, Outcome::Delivered { .. }) {
            return;
        }
        let (Some(live), Some(checkout)) = (self.enter(&delivery.task), delivery.checkout.clone())
        else {
            return;
        };
        let (this, task) = (self.clone(), delivery.task.clone());
        tokio::spawn(async move {
            let _live = live;
            // The page says what is still there, and why.
            let _ = this.clear(&task, &checkout).await;
        });
    }

    pub(super) async fn clear_copy(self: &Arc<Self>, task: &str) -> Result<(), TaskError> {
        let past = self.past(&self.tasks.basis(task).await?).await?;
        let done = |it: &&Delivery| matches!(it.outcome, Outcome::Delivered { .. });
        let delivery = past.all.iter().rev().find(done);
        self.clear_after(delivery.ok_or(TaskError::Stale)?);
        Ok(())
    }

    /// Removes the copy only when nothing in it would be lost. Git is asked without force, so that it
    /// refuses what came in after the look.
    async fn clear(&self, task: &str, checkout: &Checkout) -> Result<(), TaskError> {
        let deliveries = self.handing.ready().await?;
        let project = self.tasks.basis(task).await?.project;
        let run = self.load(task).await?;
        if let Some(run) = run.filter(|run| run.report.thread == checkout.id)
            && let Some(commit) = run.made.as_ref().map(|made| made.commit.clone())
        {
            let (tools, project) = (self.tools(), project.clone());
            let aligned = blocking(move || {
                let copy = Path::new(&run.report.checkout);
                let git = checkout::git(&tools, &project, Some(copy))?;
                checkout::verify(&git, &run)?;
                align(&git, copy, &commit)
            });
            // Then the look says what is special about it.
            let _ = aligned.await;
        }
        let left = deliveries.cleanup(&checkout.id, now()).await?;
        if left.is_none_or(|left| !left.reasons.is_empty()) {
            return Ok(());
        }
        let (tools, folder) = (self.tools(), checkout.folder.clone());
        blocking(move || {
            let git = checkout::git(&tools, &project, None)?;
            let remove = ["worktree", "remove", &folder];
            checkout::work(&git, Path::new(&project.root), &remove, &[], &[])?;
            Ok(())
        })
        .await?;
        deliveries.cleanup(&checkout.id, now()).await?;
        Ok(())
    }

    /// Begins no other delivery, and gives the one that is being written some time to end.
    pub(crate) async fn close_deliveries(&self) {
        self.handing.closed.store(true, Ordering::SeqCst);
        let until = Instant::now() + END_WITHIN;
        while self.handing.count() > 0 && Instant::now() < until {
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }
}

impl Shown {
    /// The record is for whoever knows which entries matter.
    fn is_of(&self, basis: &Basis) -> bool {
        self.seen.task == basis.task.revision
            && self.project == basis.project.revision
            && self.rules == basis.rules.as_ref().map_or(0, |it| it.revision)
    }
}

/// Boki commits the files of a copy with an index of its own, so to Git they are still changes there.
/// When the version has all commits of the copy, the copy is put on it. No file changes, and what
/// differs from the version is still a change afterwards.
fn align(git: &crate::command::Git, copy: &Path, commit: &str) -> Result<(), TaskError> {
    checkout::idle(git, copy)?;
    let line = |arguments: &[&str]| -> Result<String, TaskError> {
        let answer = String::from_utf8(git.read(copy, arguments)?).map_err(error)?;
        Ok(answer.trim_end().to_owned())
    };
    let head = line(&["rev-parse", "--verify", "HEAD"])?;
    let staged = |than: &str| -> Result<HashSet<Vec<u8>>, TaskError> {
        let names = ["diff-index", "--cached", "--name-only", "-z", than, "--"];
        let names = git.read(copy, &names)?;
        Ok(names
            .split(|b| *b == 0)
            .filter(|it| !it.is_empty())
            .map(Vec::from)
            .collect())
    };
    // What was staged and then changed again is only in that index.
    let all_elsewhere = staged(&head)?.is_disjoint(&staged(commit)?);
    if all_elsewhere && delivery::inspect::contains(git, copy, commit, &head)? {
        let reset = ["reset", "--quiet", "--mixed", commit, "--"];
        checkout::work(git, copy, &reset, &[], &[])?.success()?;
    }
    Ok(())
}
