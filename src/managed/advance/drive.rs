//! Looks what is due, and begins it. Only [`Controller::begin_run`] can reach a model. An update of
//! Boki waits for that, and for nothing else here.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use byok_store::StoreError;
use tokio::sync::{Notify, RwLock};

use super::rows::{PROJECT, STARTED};
use super::{
    AutoStep, Automation, Before, Ground, Intent, Next, Place, Queue, Ready, Snapshot, Waits,
    first, next,
};
use crate::bridge::CodeHost;
use crate::managed::Phase;
use crate::managed::checks::{Asked, NOT_NOW, Started, Who};
use crate::managed::controller::{Controller, Grant};
use crate::managed::judge::now;
use crate::rows::MAX_CAS_RETRIES;
use crate::tasks::{
    Allowance, Basis, CodeAccess, Entry, Fact, Outcome, Stage, Switch, Task, TaskError, TaskState,
    TaskStore, Verdict, Worth, decide,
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
    /// By task, what Boki could not begin by itself, and why.
    failed: Mutex<BTreeMap<String, (Failed, String)>>,
    closed: AtomicBool,
    /// Held while an agent is started.
    starting: tokio::sync::Mutex<()>,
}

/// Which of the two places a step takes.
#[derive(Clone, Copy)]
enum Lane<'a> {
    Checks,
    Agent(&'a CodeHost),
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

fn sooner(retry: &mut Option<u64>, at: u64) {
    *retry = Some(retry.map_or(at, |known| known.min(at)));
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

    /// Held by whoever starts an agent, taken before the gate.
    pub async fn start(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, TaskError> {
        let starting = self.starting.lock().await;
        if self.closed.load(Ordering::SeqCst) {
            return Err(TaskError::Updating);
        }
        Ok(starting)
    }

    /// Waits for a start that has begun, so that it is not cut off half way.
    pub async fn close(&self, within: Duration) {
        self.closed.store(true, Ordering::SeqCst);
        self.nudge();
        let _ = tokio::time::timeout(within, self.starting.lock()).await;
    }

    fn with<T>(&self, change: impl FnOnce(&mut BTreeMap<String, (Failed, String)>) -> T) -> T {
        change(&mut self.failed.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Returns when to try again.
    fn failed(&self, task: &str, why: &TaskError, now: u64) -> u64 {
        let key = if is_for_all(why) { ALL } else { task };
        self.with(|all| {
            let (known, words) = all.entry(key.to_owned()).or_default();
            *known = known.again(why, now);
            *words = why.to_string();
            known.until
        })
    }

    fn why(&self, task: &str) -> Option<String> {
        self.with(|all| all.get(task).or(all.get(ALL)).map(|(_, why)| why.clone()))
    }

    fn began(&self, task: &str) {
        self.with(|all| all.retain(|key, _| key != ALL && key != task));
    }

    fn not_before(&self, task: &str) -> u64 {
        self.with(|all| {
            let of = |key| all.get(key).map_or(0, |(it, _)| it.until);
            of(ALL).max(of(task))
        })
    }
}

/// The stored rows that a [`Snapshot`] needs beside the basis.
struct Known {
    automatic: Switch,
    pause: Switch,
    stopped: super::rows::Stopped,
    /// The thread, the phase and the generation.
    run: Option<(String, Phase, u64)>,
    queued: Switch,
    starts: Allowance,
    before: Vec<Before>,
    /// One more agent can work.
    has_room: bool,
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
        let run = run.map(|run| {
            let report = run.report;
            (report.thread, report.phase, report.generation)
        });
        let generation = run.as_ref().map_or(0, |(_, _, generation)| *generation);
        let queued = self
            .tasks
            .queued(&basis.project, &basis.task, generation)
            .await?;
        let starts = self.tasks.allowance(&basis.project).await?;
        let before = match basis.record.candidate() {
            Some(_) if !starts.fixes => vec![],
            _ => self.before(&basis.task).await?,
        };
        Ok(Known {
            starts,
            has_room: self.has_room().await?,
            queued,
            before,
            run,
            automatic: self.tasks.automatic(&basis.project).await?,
            pause: self.tasks.paused().await?,
            stopped,
            intents: intents.filter(|_| is_ours),
        })
    }

    /// The tasks that this one still waits for.
    pub(in crate::managed) async fn before(&self, task: &Task) -> Result<Vec<Before>, TaskError> {
        let (stages, unread) = self.stages(task.dependencies.iter()).await?;
        let mut before = vec![];
        for id in &task.dependencies {
            let task = ours(self.tasks.task(id).await)?;
            let is_gone = unread.contains(id)
                || task
                    .as_ref()
                    .is_none_or(|it| it.state == TaskState::Cancelled);
            if !is_gone && stages.get(id) == Some(&Stage::Finished) {
                continue;
            }
            before.push(Before {
                is_gone,
                title: task.map_or_else(|| id.clone(), |it| it.brief.title),
            });
        }
        Ok(before)
    }

    fn decided(&self, basis: &Basis, verdict: &Verdict, known: &Known, place: Place) -> Next {
        let queue = Queue {
            left: known.starts.left,
            before: &known.before,
            has_room: known.has_room,
        };
        next(&Snapshot {
            basis,
            verdict,
            phase: known.run.as_ref().map(|(_, phase, _)| *phase),
            thread: known.run.as_ref().map(|(thread, ..)| thread.as_str()),
            on: known.automatic.on,
            queue: known.queued.on.then_some(queue),
            fixes: known.starts.fixes.then_some(queue),
            asked: self.checks.waits(&basis.task.id).is_some(),
            reading: self.reviews.is_on(&basis.task.id),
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
            failed: self.driver.why(&basis.task.id),
            has_room: known.has_room,
            queued: known.queued,
            starts: known.starts,
            before: match basis.record.candidate() {
                Some(_) => vec![],
                None => known.before,
            },
            begun: known.intents.unwrap_or_default(),
        })
    }

    pub(in crate::managed) fn access(&self) -> CodeAccess {
        self.tasks.dependencies().subscribe().borrow().clone()
    }

    /// Asks only when nobody has yet.
    pub(in crate::managed) async fn reachable(&self) -> bool {
        match self.access() {
            CodeAccess::Ready(_) => true,
            CodeAccess::Unavailable(_) => false,
            CodeAccess::Checking => self.tasks.dependencies().readable().await.is_ok(),
        }
    }

    /// Runs until [`Self::close`]. `admission` is free as long as commands may begin something.
    pub(crate) async fn advance(self: Arc<Self>, host: CodeHost, admission: Arc<RwLock<()>>) {
        let mut access = self.tasks.dependencies().subscribe();
        let mut is_new = true;
        // To begin what could not begin.
        let mut retry = None;
        while !self.driver.closed.load(Ordering::SeqCst) {
            let known = access.borrow_and_update().clone();
            is_new |= retry.is_some_and(|at| at <= now());
            let watch = self.round(is_new, &mut retry, &host, &admission).await;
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
        host: &CodeHost,
        admission: &RwLock<()>,
    ) -> Result<Option<Duration>, TaskError> {
        let projects = self.tasks.automatic_projects().await?;
        let starting = self.tasks.starting_projects().await?;
        let (watch, has_ended) = self.watch().await?;
        if projects.is_empty() && starting.is_empty() && matches!(self.checks.asked(), (None, None))
        {
            *retry = None;
            return Ok(watch);
        }
        if !(is_new || has_ended) {
            return Ok(watch);
        }
        self.look_for_checks(&projects, retry, admission).await?;
        self.look_for_runs(&starting, retry, host, admission)
            .await?;
        Ok(watch)
    }

    async fn look_for_checks(
        self: &Arc<Self>,
        projects: &BTreeSet<String>,
        retry: &mut Option<u64>,
        admission: &RwLock<()>,
    ) -> Result<(), TaskError> {
        loop {
            let (asked, later) = self.checks.asked();
            *retry = later;
            // Its end is an event of its own.
            if !self.checks.is_free() || self.driver.closed.load(Ordering::SeqCst) {
                return Ok(());
            }
            let Some(asked) = asked else { break };
            if !self.reachable().await {
                return Ok(());
            }
            let at = self.driver.not_before(ALL);
            if at > now() {
                *retry = Some(at);
                return Ok(());
            }
            self.begin_asked(&asked, admission).await;
        }

        let mut ready = vec![];
        // Every version counts, whoever made it. Not each one has a run of its own.
        for task in self.tasks.of_projects(projects).await? {
            match self.look_ahead(task).await {
                Ok(Some((it, Next::Now(due)))) if !due.step.starts_agent() => ready.push(it),
                Ok(Some((_, Next::Waits(_, Waits::Until(at))))) => sooner(retry, at),
                Ok(_) => {}
                // One that can't be read must not hold up the others.
                Err(_) => log::warn!("Boki could not look what comes next for one Code task"),
            }
        }
        self.begin_one(ready, Lane::Checks, retry, admission).await;
        Ok(())
    }

    /// The first task whose turn it is of those that are queued or can be put right, if one more agent
    /// can work.
    async fn look_for_runs(
        self: &Arc<Self>,
        projects: &BTreeSet<String>,
        retry: &mut Option<u64>,
        host: &CodeHost,
        admission: &RwLock<()>,
    ) -> Result<(), TaskError> {
        let mut ready = vec![];
        for task in self.tasks.of_projects(projects).await? {
            match self.look_for_agent(task).await {
                Ok(Some((it, Next::Now(due)))) if due.step.starts_agent() => ready.push(it),
                Ok(Some((_, Next::Waits(_, Waits::Until(at))))) => sooner(retry, at),
                Ok(_) => {}
                Err(_) => log::warn!("Boki could not look whether one Code task can start"),
            }
        }
        self.begin_one(ready, Lane::Agent(host), retry, admission)
            .await;
        Ok(())
    }

    async fn begin_one(
        self: &Arc<Self>,
        mut ready: Vec<Ready>,
        lane: Lane<'_>,
        retry: &mut Option<u64>,
        admission: &RwLock<()>,
    ) {
        if ready.is_empty() || !self.reachable().await {
            return;
        }
        while let Some(at) = first(&ready) {
            let it = ready.swap_remove(at);
            let begun = match lane {
                Lane::Checks => self.begin_due(&it.task, admission).await,
                Lane::Agent(host) => self.begin_run(&it.task, host, admission).await,
            };
            let why = match begun {
                Ok(true) => {
                    self.driver.began(&it.task);
                    break;
                }
                Ok(false) => continue,
                Err(why) => why,
            };
            sooner(retry, self.driver.failed(&it.task, &why, now()));
            if is_for_all(&why) {
                break;
            }
        }
    }

    /// Follows all agents also while nobody has their page open: each has a place that another task
    /// can wait for. Returns when to look at them again, and whether one has ended.
    async fn watch(self: &Arc<Self>) -> Result<(Option<Duration>, bool), TaskError> {
        let (mut again, mut has_ended) = (None::<Duration>, false);
        for run in self.pending().await? {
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
            .served(PROJECT, &task.project, now.saturating_sub(LATELY))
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

    /// None: Boki may not start an agent for it, or can't read all of it.
    async fn look_for_agent(&self, task: Task) -> Result<Option<(Ready, Next)>, TaskError> {
        if task.state != TaskState::Todo {
            return Ok(None);
        }
        let Some(run) = ours(self.load(&task.id).await)? else {
            return Ok(None);
        };
        let generation = run.map_or(0, |run| run.report.generation);
        let project = self.tasks.project(&task.project).await?;
        let queued = self.tasks.queued(&project, &task, generation).await?;
        if !queued.on && !self.tasks.allowance(&project).await?.fixes {
            return Ok(None);
        }
        let Some(basis) = ours(self.tasks.basis(&task.id).await)? else {
            return Ok(None);
        };
        let verdict = decide(&basis.record, &self.facts_at(&basis, None).await?);
        let next = self.automation(&basis, &verdict).await?.next;
        let lately = now().saturating_sub(LATELY);
        let ready = Ready {
            served: self.served(STARTED, &task.project, lately).await?,
            task: task.id,
            project: task.project,
            is_begun: false,
            since: task.order,
        };
        Ok(Some((ready, next)))
    }

    /// Starts the agent of a task that is queued or can be put right. The run, what it takes from the
    /// project and all that the decision came from are one commit. False: it is not due any more.
    async fn begin_run(
        self: &Arc<Self>,
        task: &str,
        host: &CodeHost,
        admission: &RwLock<()>,
    ) -> Result<bool, TaskError> {
        let _permit = admission.try_read().map_err(|_| TaskError::Updating)?;
        let _starting = self.driver.start().await?;
        let guard = self.gate.lock().await;
        let basis = self.tasks.basis(task).await?;
        let known = self.known(&basis).await?;
        let verdict = decide(&basis.record, &self.facts(&basis).await?);
        let next = self.decided(&basis, &verdict, &known, self.checks.place(task));
        let (Next::Now(due), Some(service)) = (next, known.starts.service.clone()) else {
            return Ok(false);
        };
        let (checks, mut rows) = match due.step {
            AutoStep::Run => {
                let (mut checks, rows) = TaskStore::unless_paused(known.pause)?;
                checks.push(TaskStore::still_queued(&basis.task, known.queued));
                (checks, rows)
            }
            AutoStep::SendBack => {
                let mut held =
                    TaskStore::unless_held(&basis.project, known.automatic, known.pause)?;
                Self::unless_stopped(task, &known.stopped, (&mut held.0, &mut held.1))?;
                held
            }
            AutoStep::Check { .. } | AutoStep::AskReviews => return Ok(false),
        };
        rows.push(TaskStore::take_start(&basis.project, &known.starts)?);
        let grant = Grant {
            service,
            checks,
            rows,
            intent: Intent {
                task: task.to_owned(),
                project: basis.project.id.clone(),
                candidate: verdict.candidate.as_ref().map(|it| it.id.clone()),
                record: basis.record.revision(),
                step: due.step,
                ground: due.ground,
                at: now(),
                request: String::new(),
            },
        };
        let previous = self.load(task).await?;
        let begun = self.prepare(guard, host, &basis.task, previous, Some(grant));
        match begun.await {
            // The user has changed something about it, and that is looked at anew.
            Err(TaskError::Stale | TaskError::Store(StoreError::Conflict)) => Ok(false),
            begun => {
                begun?;
                self.driver.nudge();
                Ok(true)
            }
        }
    }

    /// False: it is not due any more.
    async fn begin_due(
        self: &Arc<Self>,
        task: &str,
        admission: &RwLock<()>,
    ) -> Result<bool, TaskError> {
        let basis = self.tasks.basis(task).await?;
        let verdict = decide(&basis.record, &self.facts(&basis).await?);
        let next = self.automation(&basis, &verdict).await?.next;
        if !matches!(next, Next::Now(due) if !due.step.starts_agent()) {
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
