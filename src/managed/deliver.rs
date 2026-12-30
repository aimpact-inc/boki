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
use super::controller::{Controller, blocking};
use super::judge::now;
use crate::delivery::inspect::{Left, compare};
use crate::delivery::{
    self, Aim, Checkout, Close, Deliveries, Delivery, DeliveryError, Keep, Order, Outcome, Place,
    Preview,
};
use crate::tasks::{
    Acceptance, Basis, Candidate, Delivered, Entry, Facts, Record, Reviews, Seen, Stage, Step,
    Task, TaskAction, TaskChange, TaskError, TaskState, TaskStore, UserStep, Verdict, decide,
};

const NOT_KNOWN: &str =
    "Boki lost the answer of the merge, so it can’t say yet whether it was done. Look again.";
const MERGING: &str = "Boki is still merging this version.";
const TARGET_NOT_ALLOWED: &str =
    "This project does not allow Boki to merge into that local branch.";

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
    /// The branch has the version, and some of its files are others there by now.
    pub changed_later: bool,
    /// The preview was needed, and Git gave no answer.
    pub unseen: bool,
    /// The local target couldn't be checked against GitHub.
    pub target_unverified: bool,
    /// The project has not allowed local delivery to this branch.
    pub target_not_allowed: bool,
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

/// What came of a write that was ordered.
enum Written {
    /// The record says it, or that it isn't known yet.
    Recorded,
    /// Nothing was written.
    Not(TaskError),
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

fn allows_delivery(basis: &Basis) -> bool {
    basis.task.brief.delivery.as_ref().is_some_and(|branch| {
        basis
            .rules
            .get()
            .is_some_and(|rules| rules.permits_delivery(branch))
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
        if let Some(rules) = basis
            .rules
            .get()
            .filter(|it| !it.high_risk_paths.is_empty())
            && let Some(policy) = facts.policy.as_mut()
        {
            let (tools, project) = (self.tools(), basis.project.clone());
            let (base, commit) = (version.base.clone(), version.commit.clone());
            let paths = rules.high_risk_paths.clone();
            let touches = blocking(move || {
                let git = checkout::git(&tools, &project, None)?;
                let changes = compare(&git, Path::new(&project.root), &base, &commit)?;
                Ok(changes.touches(&paths))
            });
            match touches.await {
                Ok(true) => {
                    policy.reviews = policy.reviews.take().map(|reviews| match reviews {
                        Reviews::Needed { count, other_model } => Reviews::Needed {
                            count: count.max(2),
                            other_model,
                        },
                        Reviews::Waived { .. } => Reviews::Needed {
                            count: 2,
                            other_model: false,
                        },
                    });
                }
                Ok(false) => {}
                Err(_) => policy
                    .unclear
                    .push("Boki could not verify the high-risk paths for this version.".into()),
            }
        }
        if let Some(policy) = &facts.policy
            && let Some(Reviews::Needed {
                count,
                other_model: true,
            }) = policy.reviews
        {
            facts.attests_reviewer_model = policy.review_profiles.len() >= usize::from(count);
        }
        if accepted(&basis.record).is_some_and(|(_, it)| it.candidate == version.id) {
            facts.delivered = self.past(basis).await?.state();
            if facts.delivered == Delivered::No {
                let (delivered, holds_target) = self.at_github(basis, version).await?;
                facts.delivered = delivered;
                if holds_target {
                    facts.tip = Some(version.base.clone());
                }
            }
        }
        // Someone merged it by hand and went on from there. Its commits alone don't show that: a
        // later one can have taken them back.
        if facts.delivered == Delivered::No
            && let Some(tip) = &facts.tip
            && *tip != version.base
            && *tip != version.commit
        {
            let left = self.left_at(basis, version, tip).await;
            if left.is_some_and(|left| left != Left::Nothing) {
                facts.tip = Some(version.commit.clone());
            }
        }
        Ok(facts)
    }

    /// None: the branch doesn't have the commits of the version there, or it can't be told.
    async fn left_at(&self, basis: &Basis, version: &Candidate, tip: &str) -> Option<Left> {
        let (tools, project) = (self.tools(), basis.project.clone());
        let (base, commit) = (version.base.clone(), version.commit.clone());
        let tip = tip.to_owned();
        let left = blocking(move || {
            let git = checkout::git(&tools, &project, None)?;
            let root = Path::new(&project.root);
            if !delivery::inspect::contains(&git, root, &tip, &commit)? {
                return Ok(None);
            }
            let left = delivery::inspect::left(&git, root, &base, &commit, &tip)?;
            Ok(Some(left))
        });
        left.await.ok().flatten()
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
        let mut now = past.state();
        if now == Delivered::No {
            now = self.at_github(basis, version).await?.0;
        }
        let changed = is_accepted && now != facts.delivered;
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
            handover.leftover = Some(self.leftover(checkout).await?);
        }
        handover.last = last;
        let wanted = matches!(verdict.stage, Stage::ToAccept | Stage::ToDeliver)
            && facts.delivered == Delivered::No
            && basis.task.state == TaskState::Todo;
        if !wanted || handover.merging {
            return Ok(Some(handover));
        }
        if !allows_delivery(basis) {
            let branch = basis.task.brief.delivery.as_deref().unwrap_or_default();
            let rules = basis.rules.get();
            handover.target_not_allowed = !rules.is_some_and(|it| it.permits_pull(branch));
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
        if preview.as_ref().is_some_and(|it| {
            matches!(
                it.verdict,
                delivery::Verdict::Ready | delivery::Verdict::UpToDate
            )
        }) && self.verified_tip(basis).await.is_err()
        {
            handover.target_unverified = true;
            return Ok(Some(handover));
        }
        if let Some(preview) = &preview
            && preview.verdict == delivery::Verdict::UpToDate
            && let Some(now) = &preview.now
        {
            let left = self.left_at(basis, version, now).await;
            handover.changed_later = left == Some(Left::Part);
        }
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

    async fn leftover(&self, checkout: &Checkout) -> Result<Leftover, TaskError> {
        if self.is_live(&checkout.id) {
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
                self.is_merging(task)
                    || open.iter().any(|it| it.task == *task)
                    || self.is_unsettled_at_github(task).await?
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
            let facts = self.verified_facts(&basis).await?;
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
        let error = match begun {
            Ok(Some((order, checks, merging))) => match self.write(order, checks, merging).await? {
                Written::Recorded => return Ok(()),
                Written::Not(error) => error,
            },
            Ok(None) => return Ok(()),
            Err(error) => error,
        };
        Err(if accept.is_some() {
            TaskError::Execution(format!("Accepted, but not merged. {error}"))
        } else {
            error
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
        let past = self.past(&basis).await?;
        if past.all.iter().any(|it| it.request == merge.request) {
            return Ok(None);
        }
        if !shown.is_of(&basis) || basis.record.revision() != record {
            return Err(TaskError::Stale);
        }
        let facts = self.verified_facts(&basis).await?;
        if !allows_delivery(&basis) {
            return Err(TaskError::Refused(TARGET_NOT_ALLOWED));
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
        let run = match self.load(task).await {
            // It only says which copy can go afterwards.
            Err(TaskError::OtherBoki) => None,
            run => {
                let worked_on = basis.record.worked_on(&version.id).map(|it| &it.commit);
                run?.filter(|run| run.made.as_ref().map(|made| &made.commit) == worked_on)
            }
        };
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
                owner: run.owner,
                folder: run.report.checkout,
            }),
        };
        let checks = basis.checks()?;
        let merging = self.handing.enter(task);
        let merging = merging.ok_or(TaskError::Refused(MERGING))?;
        Ok(Some((order, checks, merging)))
    }

    /// Goes on when the caller stops waiting. An error says that nobody knows whether it was merged.
    async fn write(
        self: &Arc<Self>,
        order: Order,
        checks: Vec<byok_store::runs::RowCheck>,
        merging: Merging,
    ) -> Result<Written, TaskError> {
        let this = self.clone();
        let done = tokio::spawn(async move {
            let _merging = merging;
            let (request, acceptance) = (order.request.clone(), order.acceptance.clone());
            let (host, task, expected) =
                (this.clone(), order.task.clone(), order.aim.expected.clone());
            let verify = async move {
                let changed = || {
                    DeliveryError::Refused(
                        "Verify the local delivery branch against the current GitHub target before merging.",
                    )
                };
                let basis = host.tasks.basis(&task).await.map_err(|_| changed())?;
                if !allows_delivery(&basis) {
                    return Err(DeliveryError::Refused(TARGET_NOT_ALLOWED));
                }
                let (tip, _) = host.verified_tip(&basis).await.map_err(|_| changed())?;
                if tip != Some(expected) {
                    return Err(changed());
                }
                Ok(())
            };
            let delivered = match this.handing.ready().await {
                Ok(deliveries) => {
                    deliveries
                        .deliver_verified(order, checks, now(), verify)
                        .await
                }
                Err(error) => return Ok(Written::Not(error)),
            };
            let error = match delivered {
                Ok(delivery) => {
                    this.clear_after(&delivery);
                    return Ok(Written::Recorded);
                }
                Err(error) => error,
            };
            // The intent is saved before anything is written. Without it nothing was.
            let known = this.handing.records().of(&acceptance).await;
            let known = known.map_err(|_| TaskError::Refused(NOT_KNOWN))?;
            let mut readable = known.deliveries.iter().map(|it| &it.request);
            let is_known = readable.any(|it| *it == request)
                || known.newer.contains(&request)
                || known.damaged.contains(&request);
            if !is_known {
                return Ok(Written::Not(error.into()));
            }
            // What stays unknown has a button on the page.
            let _ = this.look_back(&request, false).await;
            Ok(Written::Recorded)
        });
        done.await.map_err(|_| TaskError::Refused(NOT_KNOWN))?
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

    pub(super) async fn settle_merge(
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
        let Some(checkout) = delivery.checkout.clone() else {
            return;
        };
        let Some(live) = self.enter(&checkout.id) else {
            return;
        };
        let (this, task) = (self.clone(), delivery.task.clone());
        let delivered = delivery.aim.candidate.clone();
        tokio::spawn(async move {
            let _live = live;
            // The page says what is still there, and why.
            let _ = this.clear(&task, &checkout, &delivered).await;
        });
    }

    pub(super) async fn clear_copy(self: &Arc<Self>, task: &str) -> Result<(), TaskError> {
        self.tasks.verified_task(task).await?;
        let past = self.past(&self.tasks.basis(task).await?).await?;
        let done = |it: &&Delivery| matches!(it.outcome, Outcome::Delivered { .. });
        let delivery = past.all.iter().rev().find(done);
        self.clear_after(delivery.ok_or(TaskError::Stale)?);
        Ok(())
    }

    /// Removes the copy only when the look right before it found nothing that would be lost. Then its
    /// own index and `HEAD` are put on the version, without the branch that it may be on, so that Git
    /// removes it without force. Git refuses what came in since, but not a file that it ignores.
    ///
    /// The index is merged from the old `HEAD` to the version: under its own lock Git changes only
    /// entries that are as in the one or the other. What somebody has staged since the look stays,
    /// and is then in the way of the removal.
    ///
    /// The copy has the files that somebody worked on. `delivered` can be the same change on another
    /// base, and then the copy is compared with what it was made into, which Boki keeps.
    async fn clear(
        &self,
        task: &str,
        checkout: &Checkout,
        delivered: &str,
    ) -> Result<(), TaskError> {
        let deliveries = self.handing.ready().await?;
        let Basis {
            project, record, ..
        } = self.tasks.basis(task).await?;
        let mut versions = record.candidates().rev();
        let version = versions.find(|it| it.commit == delivered);
        let made = version.and_then(|it| record.worked_on(&it.id));
        let made = made.map_or(delivered, |it| &it.commit).to_owned();
        // A commit that somebody makes after the look then stops the clean-up.
        let (tools, first, of) = (self.tools(), checkout.clone(), project.clone());
        let head = blocking(move || {
            if !first.owns(Path::new(&of.common_dir)) {
                return Err(TaskError::BindingChanged);
            }
            let copy = Path::new(&first.folder);
            let git = checkout::git(&tools, &of, Some(copy))?;
            let head = git.read(copy, &["rev-parse", "--verify", "HEAD"])?;
            Ok(String::from_utf8_lossy(&head).trim_end().to_owned())
        });
        let head = head.await;
        let left = deliveries.cleanup(&checkout.id, &made, now()).await?;
        if left.is_none_or(|it| it.checkout != *checkout || !it.reasons.is_empty()) {
            return Ok(());
        }
        let (_, current, _, _) = self.tasks.verified_task(task).await?;
        if current != project {
            return Err(TaskError::BindingChanged);
        }
        let head = head?;
        let version = made.clone();
        let (tools, original) = (self.tools(), checkout.clone());
        let removed = blocking(move || {
            let copy = Path::new(&original.folder);
            let verify = || {
                original
                    .owns(Path::new(&project.common_dir))
                    .then_some(())
                    .ok_or(TaskError::BindingChanged)
            };
            verify()?;
            let git = checkout::git(&tools, &project, Some(copy))?;
            // Each Git process can outlive the checkout at this path.
            let change = |cwd: &Path, args: &[&str], input: &[u8]| -> Result<(), TaskError> {
                verify()?;
                checkout::work(&git, cwd, args, &[], input)?.success()?;
                Ok(())
            };
            // A name without content, as after `git add -N`, would be in the way of the merge. Git
            // takes no entry out whose content is neither in the file nor in `HEAD`.
            let names = ["diff-files", "--diff-filter=A", "--name-only", "-z"];
            let names = git.read(copy, &names)?;
            if !names.is_empty() {
                let out = [
                    "--literal-pathspecs",
                    "rm",
                    "--cached",
                    "--quiet",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ];
                change(copy, &out, &names)?;
            }
            // In this order the look understands a clean-up that broke off in between.
            let files = ["read-tree", "-i", "-m", &head, &version];
            change(copy, &files, &[])?;
            let detach = ["update-ref", "--no-deref", "HEAD", &version, &head];
            change(copy, &detach, &[])?;
            let remove = ["worktree", "remove", &original.folder];
            change(Path::new(&project.root), &remove, &[])
        });
        // What came in meanwhile is on the page, and so is that there is nothing.
        let _ = removed.await;
        deliveries.cleanup(&checkout.id, &made, now()).await?;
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
    pub(super) fn is_of(&self, basis: &Basis) -> bool {
        self.seen.task == basis.task.revision
            && self.project == basis.project.revision
            && self.rules == basis.rules.revision()
    }
}
