//! Looks what is due, and begins it. It has no way to the Host: nothing here can reach a model, and
//! an update of Boki does not wait for it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use byok_store::StoreError;
use tokio::sync::{Notify, RwLock};

use super::{
    AutoStep, Automation, Ground, Intent, Next, Place, Ready, Snapshot, Waits, first, next,
};
use crate::managed::Phase;
use crate::managed::checks::{Asked, NOT_NOW, Started, Who};
use crate::managed::controller::Controller;
use crate::managed::judge::now;
use crate::rows::MAX_CAS_RETRIES;
use crate::tasks::{
    Basis, CodeAccess, Entry, Fact, Outcome, Switch, Task, TaskError, TaskState, TaskStore,
    Verdict, Worth, decide,
};

/// While an agent works. Only `hc` on this computer is asked.
const WATCH_EVERY: Duration = Duration::from_secs(3);
/// No sooner than anybody else looks at `hc` and GitHub again.
const RETRY_FIRST: u64 = 45_000;
const RETRY_LAST: u64 = 30 * 60_000;
/// How far back it counts who had a turn.
const LATELY: u64 = 24 * 60 * 60_000;
/// In place of a task, for what keeps all of them waiting.
const ALL: &str = "";

#[derive(Default)]
pub(in crate::managed) struct Driver {
    pub wake: Arc<Notify>,
    /// By task, what Boki could not begin by itself.
    failed: Mutex<BTreeMap<String, Failed>>,
    closed: AtomicBool,
}

#[derive(Clone, Copy, Default)]
pub(in crate::managed) struct Failed {
    times: u32,
    /// When to try again.
    pub until: u64,
}

impl Failed {
    /// It takes longer each time.
    pub fn again(self, why: &TaskError, now: u64) -> Self {
        let times = self.times.saturating_add(1);
        // Nothing begins while the Host knows that hc or GitHub is gone, so the first try after that
        // can be at once.
        let free = u32::from(matches!(why, TaskError::Dependency(_)));
        let wait = match times - free {
            0 => 0,
            more => (RETRY_FIRST << (more - 1).min(16)).min(RETRY_LAST),
        };
        Self {
            times,
            until: now + wait,
        }
    }
}

/// Whether another task would fail for the same reason.
fn is_for_all(why: &TaskError) -> bool {
    matches!(why, TaskError::Dependency(_) | TaskError::Updating)
}

impl Driver {
    /// Something is different now.
    pub fn nudge(&self) {
        self.wake.notify_one();
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.nudge();
    }

    fn with<T>(&self, change: impl FnOnce(&mut BTreeMap<String, Failed>) -> T) -> T {
        change(&mut self.failed.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Returns when to try again.
    fn failed(&self, task: &str, why: &TaskError, now: u64) -> u64 {
        let key = if is_for_all(why) { ALL } else { task };
        self.with(|all| {
            let known = all.entry(key.to_owned()).or_default();
            *known = known.again(why, now);
            known.until
        })
    }

    fn began(&self, task: &str) {
        self.with(|all| all.retain(|key, _| key != ALL && key != task));
    }

    fn not_before(&self, task: &str) -> u64 {
        let until = |all: &mut BTreeMap<String, Failed>| {
            let of = |key| all.get(key).map_or(0, |it| it.until);
            of(ALL).max(of(task))
        };
        self.with(until)
    }
}

/// The stored rows that a [`Snapshot`] needs beside the basis.
struct Known {
    automatic: Switch,
    pause: Switch,
    stopped: super::rows::Stopped,
    run: Option<(String, Phase)>,
    /// None: something of this task is of another version of Boki.
    intents: Option<Vec<Intent>>,
}

fn ours<T>(read: Result<T, TaskError>) -> Result<Option<T>, TaskError> {
    match read {
        Err(TaskError::NeedsNewerBoki | TaskError::OtherBoki) => Ok(None),
        read => read.map(Some),
    }
}

impl Controller {
    /// The user has changed something that can matter to all projects. What could not begin is tried
    /// at once.
    pub(crate) fn look_anew(&self) {
        self.driver.with(BTreeMap::clear);
        self.checks.look_anew();
        self.driver.nudge();
    }

    async fn known(&self, basis: &Basis) -> Result<Known, TaskError> {
        let task = &basis.task.id;
        let run = ours(self.load(task).await)?;
        let stopped = ours(self.stopped(task).await)?;
        let intents = ours(self.intents(task).await)?;
        let is_ours = run.is_some() && stopped.is_some();
        let (run, stopped) = (run.flatten(), stopped.flatten());

        Ok(Known {
            automatic: self.tasks.automatic(&basis.project).await?,
            pause: self.tasks.paused().await?,
            stopped,
            run: run.map(|run| (run.report.thread, run.report.phase)),
            intents: intents.filter(|_| is_ours),
        })
    }

    fn decided(&self, basis: &Basis, verdict: &Verdict, known: &Known, place: Place) -> Next {
        next(&Snapshot {
            basis,
            verdict,
            phase: known.run.as_ref().map(|(_, phase)| *phase),
            thread: known.run.as_ref().map(|(thread, _)| thread.as_str()),
            on: known.automatic.on,
            paused: known.pause.on,
            stop: known.stopped.as_ref().map(|(_, stop)| stop),
            place,
            intents: known.intents.as_deref(),
            ready: !matches!(self.access(), CodeAccess::Unavailable(_)),
            not_before: self.driver.not_before(&basis.task.id),
            now: now(),
        })
    }

    pub(in crate::managed) async fn automation(
        &self,
        basis: &Basis,
        verdict: &Verdict,
    ) -> Result<Automation, TaskError> {
        // First, so that the intent of a check that begins meanwhile is among them.
        let place = self.checks.place(&basis.task.id);
        let known = self.known(basis).await?;
        Ok(Automation {
            on: known.automatic.on,
            next: self.decided(basis, verdict, &known, place),
            begun: known.intents.unwrap_or_default(),
        })
    }

    fn access(&self) -> CodeAccess {
        self.tasks.dependencies().subscribe().borrow().clone()
    }

    /// Asks only when nobody has yet.
    async fn reachable(&self) -> bool {
        match self.access() {
            CodeAccess::Ready(_) => true,
            CodeAccess::Unavailable(_) => false,
            CodeAccess::Checking => self.tasks.dependencies().readable().await.is_ok(),
        }
    }

    /// Runs until [`Self::close`]. `admission` is free as long as commands may begin something.
    pub(crate) async fn advance(self: Arc<Self>, admission: Arc<RwLock<()>>) {
        let mut access = self.tasks.dependencies().subscribe();
        let mut is_new = true;
        // To begin what could not begin.
        let mut retry = None;
        while !self.driver.closed.load(Ordering::SeqCst) {
            let known = access.borrow_and_update().clone();
            is_new |= retry.is_some_and(|at| at <= now());
            let watch = self.round(is_new, &mut retry, &admission).await;
            let watch = watch.unwrap_or_else(|_| {
                log::warn!("Boki could not look what comes next for the Code tasks");
                retry = Some(now() + RETRY_FIRST);
                None
            });
            let retry = retry.map(|at| Duration::from_millis(at.saturating_sub(now())));
            let timer = async {
                match watch.into_iter().chain(retry).min() {
                    Some(wait) => tokio::time::sleep(wait).await,
                    None => std::future::pending().await,
                }
            };
            // Each look at `hc` and GitHub is published, also those that this makes itself.
            let changed = async {
                let _ = access.wait_for(|now| !now.is_as(&known)).await;
            };
            is_new = tokio::select! {
                () = self.driver.wake.notified() => true,
                () = changed => true,
                () = timer => false,
            };
        }
    }

    /// Returns when to look at the agents again. `retry` stays as it is unless this decides anew.
    async fn round(
        self: &Arc<Self>,
        is_new: bool,
        retry: &mut Option<u64>,
        admission: &RwLock<()>,
    ) -> Result<Option<Duration>, TaskError> {
        let projects = self.tasks.automatic_projects().await?;
        if projects.is_empty() && matches!(self.checks.asked(), (None, None)) {
            *retry = None;
            return Ok(None);
        }
        let (watch, has_ended) = self.watch(&projects).await?;
        if !(is_new || has_ended) {
            return Ok(watch);
        }
        loop {
            let (asked, later) = self.checks.asked();
            *retry = later;
            // Its end is an event of its own.
            if !self.checks.is_free() || self.driver.closed.load(Ordering::SeqCst) {
                return Ok(watch);
            }
            let Some(asked) = asked else { break };
            if !self.reachable().await {
                return Ok(watch);
            }
            let at = self.driver.not_before(ALL);
            if at > now() {
                *retry = Some(at);
                return Ok(watch);
            }
            self.begin_asked(&asked, admission).await;
        }

        let mut ready = vec![];
        // Every version counts, whoever made it. Not each one has a run of its own.
        for task in self.tasks.of_projects(&projects).await? {
            match self.look_ahead(task).await {
                Ok(Some((it, Next::Now(_)))) => ready.push(it),
                Ok(Some((_, Next::Waits(_, Waits::Until(at))))) => {
                    *retry = Some(retry.map_or(at, |known| known.min(at)));
                }
                Ok(_) => {}
                // One that can't be read must not hold up the others.
                Err(_) => log::warn!("Boki could not look what comes next for one Code task"),
            }
        }
        if ready.is_empty() || !self.reachable().await {
            return Ok(watch);
        }
        while let Some(at) = first(&ready) {
            let it = ready.swap_remove(at);
            let why = match self.begin_due(&it.task, admission).await {
                Ok(true) => {
                    self.driver.began(&it.task);
                    break;
                }
                Ok(false) => continue,
                Err(why) => why,
            };
            let at = self.driver.failed(&it.task, &why, now());
            *retry = Some(retry.map_or(at, |known| known.min(at)));
            if is_for_all(&why) {
                break;
            }
        }
        Ok(watch)
    }

    /// Follows the agents of these projects also while nobody has their page open. Returns when to
    /// look at them again, and whether one has ended.
    async fn watch(
        self: &Arc<Self>,
        projects: &BTreeSet<String>,
    ) -> Result<(Option<Duration>, bool), TaskError> {
        let (mut again, mut has_ended) = (None::<Duration>, false);
        for run in self.pending().await? {
            let project = self.tasks.task(&run.task).await.map(|task| task.project);
            if !project.is_ok_and(|project| projects.contains(&project)) {
                continue;
            }
            if !self.reachable().await {
                return Ok((None, has_ended));
            }
            let _guard = self.gate.lock().await;
            let Some(mut run) = self.load(&run.task).await? else {
                continue;
            };
            let is_kept = self.reconcile(&mut run).await.is_ok();
            if is_kept && !run.report.phase.is_open() {
                has_ended = true;
                continue;
            }
            let wait = match run.report.phase {
                Phase::Uncertain => Duration::from_millis(RETRY_FIRST),
                _ => WATCH_EVERY,
            };
            again = Some(again.map_or(wait, |known| known.min(wait)));
        }
        Ok((again, has_ended))
    }

    /// What the user asked for while Boki had the place. It begins, waits longer, or is given up.
    async fn begin_asked(self: &Arc<Self>, asked: &Asked, admission: &RwLock<()>) {
        let begun = match admission.try_read() {
            Ok(_permit) => self.run_asked(asked).await,
            Err(_) => Err(TaskError::Updating),
        };
        match begun {
            Ok(()) => {}
            Err(
                why @ (TaskError::Dependency(_)
                | TaskError::RepositoryUnavailable
                | TaskError::Updating),
            ) => self.checks.put_off(asked, &why),
            // There is nothing to run any more, and the page shows how it stands.
            Err(TaskError::Stale | TaskError::Refused(NOT_NOW)) => self.checks.forget(asked),
            Err(why) => self.checks.refuse(asked, &why),
        }
    }

    /// Without the branch that it goes to, because that takes Git.
    async fn look_ahead(&self, task: Task) -> Result<Option<(Ready, Next)>, TaskError> {
        let now = now();
        if task.state != TaskState::Todo {
            return Ok(None);
        }
        let Some(basis) = ours(self.tasks.basis(&task.id).await)? else {
            return Ok(None);
        };
        let Some(version) = basis.record.candidate() else {
            return Ok(None);
        };
        let verdict = decide(&basis.record, &self.facts_at(&basis, None).await?);
        let found = self.automation(&basis, &verdict).await?;
        // An attempt that didn't finish is not half of anything. Otherwise a check that never does
        // would keep the place for all its attempts.
        let counts = |id: &str| {
            let judged = verdict.evidence.iter().find(|it| it.evidence == id);
            judged.is_some_and(|it| it.worth == Worth::Counts)
        };
        let is_result = |fact: &Fact| matches!(fact, Fact::Check { outcome, .. } if *outcome != Outcome::Unfinished);
        let mut results = basis.record.evidence();
        let has_result =
            results.any(|(id, it)| it.candidate == version.id && is_result(&it.fact) && counts(id));
        let is_retry = matches!(&found.next, Next::Now(due) if due.ground == Ground::Unfinished);
        let is_begun = has_result && !is_retry;
        let put_up = basis.record.entries.iter().rev();
        let mut put_up = put_up.filter(|it| matches!(it.entry, Entry::Candidate(_)));
        let since = put_up.next().map_or(0, |it| it.at);
        let served = self
            .served(&task.project, now.saturating_sub(LATELY))
            .await?;
        let ready = Ready {
            task: task.id,
            project: task.project,
            is_begun,
            since,
            served,
        };
        Ok(Some((ready, found.next)))
    }

    /// False: it is not due any more.
    async fn begin_due(
        self: &Arc<Self>,
        task: &str,
        admission: &RwLock<()>,
    ) -> Result<bool, TaskError> {
        let basis = self.tasks.basis(task).await?;
        let verdict = decide(&basis.record, &self.facts(&basis).await?);
        if !matches!(self.automation(&basis, &verdict).await?.next, Next::Now(_)) {
            return Ok(false);
        }
        let verified = match self.verified_tip(&basis).await {
            // The user has just changed it, and that is looked at anew.
            Err(TaskError::Stale) => return Ok(false),
            verified => verified?,
        };
        let _permit = admission.try_read().map_err(|_| TaskError::Updating)?;
        let Some((turn, stop)) = self.checks.enter(task, Who::Boki) else {
            return Ok(false);
        };
        self.recover_checks().await?;
        let mut begun = Err(StoreError::Conflict.into());
        for _ in 0..MAX_CAS_RETRIES {
            begun = self.begin_intent(task, &verified).await;
            if !matches!(begun, Err(TaskError::Store(StoreError::Conflict))) {
                break;
            }
        }
        let Some((basis, started)) = begun? else {
            return Ok(false);
        };
        let this = self.clone();
        tokio::spawn(async move {
            let _turn = turn;
            this.run_to_end(&basis, started, &stop).await;
        });
        Ok(true)
    }

    /// Decides again on what is stored now. The intent, the check that it begins and all that the
    /// decision came from are one commit. The target has all that GitHub has, as it was verified.
    async fn begin_intent(
        &self,
        task: &str,
        (tip, ready): &(Option<String>, crate::tasks::Ready),
    ) -> Result<Option<(Basis, Started)>, TaskError> {
        let _guard = self.gate.lock().await;
        // Another account or another core is an event of its own.
        if self.tasks.dependencies().still_current(ready).is_err() {
            return Ok(None);
        }
        let basis = self.tasks.basis(task).await?;
        let known = self.known(&basis).await?;
        // The facts have another one when the user has merged the version and went on.
        let now_at = self.local_tip(&basis).await;
        if now_at != *tip {
            return Ok(None);
        }
        let verdict = decide(&basis.record, &self.facts_at(&basis, now_at).await?);
        let Next::Now(due) = self.decided(&basis, &verdict, &known, Place::Free) else {
            return Ok(None);
        };
        let AutoStep::Check { check, .. } = &due.step else {
            return Ok(None);
        };
        let mut rules = basis
            .rules
            .get()
            .into_iter()
            .flat_map(|rules| &rules.checks);
        let check = rules.find(|it| it.name == *check).cloned();
        let (Some(check), Some(version)) = (check, &verdict.candidate) else {
            return Ok(None);
        };
        let mut intent = Intent {
            task: task.to_owned(),
            project: basis.project.id.clone(),
            candidate: Some(version.id.clone()),
            record: basis.record.revision(),
            step: due.step,
            ground: due.ground,
            at: now(),
            request: String::new(),
        };
        intent.request = intent.request()?;
        let (mut checks, mut rows) =
            TaskStore::unless_held(&basis.project, known.automatic, known.pause)?;
        Self::unless_stopped(task, &known.stopped, (&mut checks, &mut rows))?;
        checks.extend(basis.checks()?);
        rows.push(intent.row()?);
        let begun = self.open_check(task, version, check, intent.request, (checks, rows));
        let started = begun.await?;
        Ok(Some((basis, started)))
    }
}
