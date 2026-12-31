use super::advance::{self, AutoStep};
use super::candidate::Made;
use super::{Action, Limit, Phase, Report, candidate, checkout};
use crate::bridge::CodeHost;
use crate::command::Tools;
use crate::delivery::inspect::is_commit;
use crate::execution::{self, Launch, Receipt};
use crate::rows::{json_change, keys};
use crate::tasks::{
    Agent, By, Project, ReviewProfile, Step, Task, TaskAction, TaskChange, TaskError, TaskState,
    TaskStore, decide,
};
use byok_bot_collaboration::rules::{Ending, Failure, Quota, Source};
use byok_bot_collaboration::views::{PAGE_MAX, TurnView, Views, Which};
use byok_bot_collaboration::{PersonId, ThreadId, TurnId};
use byok_kernel::TenantId;
use byok_store::{
    SqliteStore,
    runs::{Place, RowChange, RowCheck, RunStore, write_rows},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, PoisonError};
use tokio::sync::{Mutex, MutexGuard};

pub(super) const AREA: &str = "boki.code_run";
const ARCHIVE: &str = "boki.code_previous";
const ACTIVE: &str = "active";
const THREAD: &str = "thread";
/// Any other shape of a [`Run`] needs the next number.
const FORMAT: u32 = 5;
/// The first one whose [`Run::owner`] counts.
const WITH_OWNER: u32 = 3;

const NO_ROOM: &str = "No other agent can work now. Wait until one has finished, or stop a task.";

pub(super) fn error(e: impl ToString) -> TaskError {
    TaskError::Execution(e.to_string())
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Run {
    format: u32,
    pub task: String,
    revision: u64,
    project_revision: u64,
    pub report: Report,
    pub common: String,
    pub git_dir: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<crate::git::WorktreeIdentity>,
    pub core: String,
    pub launch: Option<Launch>,
    pub receipt: Option<Receipt>,
    /// Boki has started it by itself, and may only do so with this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<ReviewProfile>,
    /// What the offer named, whoever has started it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used: Option<ReviewProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
    /// The attempt in the record of the task, how far that was read for the prompt, and the version
    /// that was there then.
    pub attempt: u32,
    /// What it was asked for, see [`crate::tasks::Facts::brief`].
    pub brief: String,
    pub told: u64,
    pub replaces: Option<String>,
    /// The earlier work that it was given.
    pub given: Option<Content>,
    pub made: Option<Made>,
    #[serde(skip)]
    version: Option<u64>,
}

/// What an earlier run left, for the next one to go on from.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Content {
    pub commit: String,
    pub base: String,
    /// Who worked on it, as far as no version tells.
    pub makers: Vec<By>,
}

/// What lets Boki start a run by itself, for the commit that makes it.
pub(super) struct Grant {
    /// The only one that the user has allowed for it.
    pub service: ReviewProfile,
    pub checks: Vec<RowCheck>,
    pub rows: Vec<RowChange>,
    /// To send the present version back is a part of the start.
    pub intent: super::advance::Intent,
}

impl Run {
    pub fn makers(&self, bot: &str, model: Option<String>) -> Vec<By> {
        let mut makers = self
            .given
            .as_ref()
            .map_or_else(Vec::new, |it| it.makers.clone());
        makers.extend(self.launch.as_ref().map(|launch| {
            By::Agent(Agent {
                id: bot.to_owned(),
                run: launch.attempt.clone(),
                model,
            })
        }));
        makers
    }
    pub fn set(&mut self, phase: Phase, why: impl Into<String>) {
        self.report.phase = phase;
        self.report.summary = why.into();
    }
}

pub(crate) struct Controller {
    pub(super) tasks: TaskStore,
    pub(super) db: Arc<SqliteStore>,
    pub(super) tenant: TenantId,
    pub(super) views: Views,
    pub(super) owner: PersonId,
    /// The agent that works on tasks.
    pub(super) bot: String,
    pub(super) root: PathBuf,
    /// Only for deciding and saving, so that nobody waits for a long Git command or a check. Such
    /// work is on a row first, and looks at it again afterwards.
    pub(super) gate: Mutex<()>,
    /// The runs whose working copy this process works on without the gate. Not their tasks: the next
    /// run has a copy of its own, and must not be refused for what is still done in the last one.
    live: Arc<std::sync::Mutex<HashSet<String>>>,
    pub(super) checks: super::checks::Runner,
    pub(super) reviews: super::review::Reviews,
    pub(super) handing: super::deliver::Handing,
    pub(super) pulls: super::pull::Pulls,
    pub(super) plans: super::rebase::Plans,
    pub(super) driver: super::advance::Driver,
}

/// While it is held, nobody else works on the working copy of this run.
pub(super) struct Live(Arc<std::sync::Mutex<HashSet<String>>>, String);

impl Drop for Live {
    fn drop(&mut self) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.remove(&self.1);
    }
}

/// None when the service left anything out.
fn limit_of(service: Option<&ReviewProfile>, quota: &Quota) -> Option<Limit> {
    let at = chrono::DateTime::parse_from_rfc3339(quota.resets_at.as_ref()?).ok()?;
    Some(Limit {
        service: service?.clone(),
        scope: quota.scope.clone()?,
        resets_at: u64::try_from(at.timestamp_millis()).ok()?,
    })
}

pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, TaskError> + Send + 'static,
) -> Result<T, TaskError> {
    tokio::task::spawn_blocking(work).await.map_err(error)?
}

impl Controller {
    pub(crate) fn new(
        tasks: TaskStore,
        views: Views,
        owner: PersonId,
        bot: String,
        root: PathBuf,
        environment: Option<super::checks::Environment>,
    ) -> Self {
        let driver = super::advance::Driver::default();
        Self {
            db: tasks.store.clone(),
            tenant: tasks.tenant.clone(),
            handing: super::deliver::Handing::new(&tasks, environment.clone()),
            pulls: super::pull::Pulls::default(),
            tasks,
            views,
            owner,
            bot,
            checks: super::checks::Runner::new(&root, environment, driver.wake.clone()),
            driver,
            reviews: super::review::Reviews::new(),
            plans: Default::default(),
            root,
            gate: Mutex::new(()),
            live: Arc::default(),
        }
    }

    pub(super) fn tools(&self) -> Arc<Tools> {
        self.tasks.dependencies().tools.clone()
    }

    /// None: it is taken.
    pub(super) fn enter(&self, run: &str) -> Option<Live> {
        let mut all = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        all.insert(run.to_owned())
            .then(|| Live(self.live.clone(), run.to_owned()))
    }

    pub(super) fn is_live(&self, run: &str) -> bool {
        let all = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        all.contains(run)
    }

    /// The run as it is stored now, when it still is this one.
    async fn again(&self, run: &Run, phase: Phase) -> Result<Option<Run>, TaskError> {
        let now = self.load(&run.task).await?;
        Ok(now.filter(|now| now.report.thread == run.report.thread && now.report.phase == phase))
    }
    pub(super) async fn load(&self, id: &str) -> Result<Option<Run>, TaskError> {
        let Some(r) = self.db.load_row(&self.tenant, AREA, id).await? else {
            return Ok(None);
        };
        let mut run: Run = serde_json::from_str(&r.value).map_err(|_| TaskError::OtherBoki)?;
        // The first recoverable runs have no authority to remove a checkout.
        if !(2..=FORMAT).contains(&run.format)
            || run.task != id
            || (run.format < WITH_OWNER && run.owner.is_some())
        {
            return Err(TaskError::OtherBoki);
        }
        run.version = Some(r.revision);
        Ok(Some(run))
    }
    pub(super) async fn by_thread(&self, thread: &str) -> Result<Run, TaskError> {
        let ids = keys(&*self.db, &self.tenant, AREA, THREAD, thread).await?;
        let [id] = ids.as_slice() else {
            return Err(TaskError::Stale);
        };
        self.load(id)
            .await?
            .filter(|r| r.report.thread == thread)
            .ok_or(TaskError::Stale)
    }
    /// The first one is the run, because Boki asks for it when it opens the thread. The main
    /// conversation can add others, also in words from a phone: none of them may work here or tell
    /// how the run has ended.
    pub(super) async fn turns(&self, thread: &ThreadId) -> Result<Vec<TurnView>, TaskError> {
        let from = Which::After(0);
        let turns = self
            .views
            .turns(&self.tenant, &self.owner, thread, from, PAGE_MAX);
        Ok(turns.await.map_err(error)?.items)
    }
    pub(super) async fn save(
        &self,
        run: &mut Run,
        previous: Option<&Run>,
    ) -> Result<(), TaskError> {
        self.save_with(run, previous, (vec![], vec![])).await
    }

    async fn save_with(
        &self,
        run: &mut Run,
        previous: Option<&Run>,
        (checks, more): (Vec<RowCheck>, Vec<RowChange>),
    ) -> Result<(), TaskError> {
        let mut index = vec![
            Place {
                index: "runs".into(),
                group: String::new(),
                at: 0,
            },
            Place {
                index: THREAD.into(),
                group: run.report.thread.clone(),
                at: 0,
            },
        ];
        if let Some(launch) = &run.launch {
            index.push(Place {
                index: "attempt".into(),
                group: launch.attempt.clone(),
                at: 0,
            });
        }
        if run.report.phase.is_open() {
            index.push(Place {
                index: ACTIVE.into(),
                group: String::new(),
                at: 0,
            });
        }
        let mut changes = vec![json_change(
            AREA,
            run.task.clone(),
            run.version,
            run,
            index,
        )?];
        if let Some(old) = previous {
            changes.push(json_change(
                ARCHIVE,
                old.report.thread.clone(),
                None,
                old,
                vec![],
            )?);
        }
        changes.extend(more);
        write_rows(&*self.db, &self.tenant, checks, changes).await?;
        run.version = Some(run.version.unwrap_or(0) + 1);
        // Whoever has seen its end, the next one may have waited for it.
        if !run.report.phase.is_active() {
            self.driver.nudge();
        }
        Ok(())
    }

    /// Those that are open, as far as this Boki can read them. One of another version must not hold
    /// up all other tasks for good.
    pub(super) async fn pending(&self) -> Result<Vec<Run>, TaskError> {
        let mut runs = vec![];
        for id in keys(&*self.db, &self.tenant, AREA, ACTIVE, "").await? {
            match self.load(&id).await {
                Ok(run) => runs.extend(run),
                Err(TaskError::OtherBoki) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(runs)
    }

    /// The runs that have a place of the device. Only this computer is asked, so that they can be
    /// stopped while GitHub or `hc` is away.
    pub(crate) async fn active(self: &Arc<Self>) -> Result<Vec<super::Active>, TaskError> {
        let _guard = self.gate.lock().await;
        let mut active = self.pending().await?;
        for run in &mut active {
            // Whoever stopped it may only ever ask this again.
            if run.report.phase == Phase::Stopping {
                self.reconcile(run).await?;
            }
        }
        active.retain(|run| run.report.phase.is_active());
        let of = |run: Run| (run.task, run.revision, run.report.generation);
        Ok(active.into_iter().map(of).collect())
    }

    /// Whether one more agent can work.
    pub(super) async fn has_room(&self) -> Result<bool, TaskError> {
        let all = self.pending().await?;
        let active = all.iter().filter(|run| run.report.phase.is_active());
        Ok(active.count() < super::AGENTS_MAX)
    }

    pub(crate) async fn before_change(
        &self,
        action: &TaskAction,
    ) -> Result<Option<MutexGuard<'_, ()>>, TaskError> {
        // What only touches the switches waits for nobody.
        if action.is_switch() {
            return Ok(None);
        }
        let guard = self.gate.lock().await;
        self.refuse_while_merging(action).await?;
        match action {
            TaskAction::Change { task, change, .. } => {
                if let Some(run) = self.load(task).await?
                    && run.report.phase.is_open()
                    && !(run.report.phase == Phase::Running
                        && matches!(change, TaskChange::Pause { .. } | TaskChange::Resume))
                {
                    return Err(error("Stop this attempt before editing the task."));
                }
            }
            TaskAction::Rebind { .. }
                if !self.pending().await?.is_empty() || !self.open_checks().await?.is_empty() =>
            {
                return Err(error(
                    "Wait for the running task before moving the project.",
                ));
            }
            _ => {}
        }
        Ok(Some(guard))
    }

    /// Whether the run is still for this task and this project. Its base may be behind by now, and
    /// what came first can be open again: that must not hold up the work on it.
    async fn verify_run(&self, run: &Run) -> Result<(Task, Project, PathBuf, String), TaskError> {
        let (task, project, ready, github) = self.tasks.verified_task(&run.task).await?;
        if task.state != TaskState::Todo {
            return Err(TaskError::Refused("Resume the task first."));
        }
        if ready.core_id != run.core
            || project.revision != run.project_revision
            || project.common_dir != run.common
        {
            return Err(TaskError::BindingChanged);
        }
        Ok((task, project, ready.socket, github))
    }

    /// Right before the launch it also has to begin where the task goes now.
    pub(super) async fn verify_launch(&self, run: &Run) -> Result<PathBuf, TaskError> {
        let (task, project, socket, github) = self.verify_run(run).await?;
        if task.revision != run.revision {
            return Err(TaskError::Stale);
        }
        if self.base(&task, &project, github).await? != run.report.base {
            return Err(TaskError::BindingChanged);
        }
        self.verify_copy(run, &project, true).await?;
        Ok(socket)
    }

    pub(super) async fn base(
        &self,
        task: &Task,
        project: &Project,
        github: String,
    ) -> Result<String, TaskError> {
        let (tools, project) = (self.tools(), project.clone());
        let delivery = task.brief.delivery.clone();
        blocking(move || {
            let git = checkout::git(&tools, &project, None)?;
            checkout::base(&git, &project, delivery.as_deref(), &github)
        })
        .await
    }

    async fn verify_copy(&self, run: &Run, project: &Project, idle: bool) -> Result<(), TaskError> {
        let (tools, project, run) = (self.tools(), project.clone(), run.clone());
        blocking(move || {
            let copy = checkout::original(&run)?;
            let git = checkout::git(&tools, &project, Some(copy))?;
            checkout::verify(&git, &run)?;
            if idle { checkout::idle(copy) } else { Ok(()) }
        })
        .await
    }

    pub(crate) async fn approval(
        &self,
        attempt: &str,
    ) -> Result<Option<MutexGuard<'_, ()>>, TaskError> {
        let ids = keys(&*self.db, &self.tenant, AREA, "attempt", attempt).await?;
        if ids.is_empty() {
            return Ok(None);
        }
        let guard = self.gate.lock().await;
        let [id] = ids.as_slice() else {
            return Err(TaskError::Stale);
        };
        let run = self.load(id).await?.ok_or(TaskError::Stale)?;
        let launch = run
            .launch
            .as_ref()
            .filter(|l| l.attempt == attempt && run.report.phase == Phase::Running)
            .ok_or(TaskError::Stale)?;
        let (task, project, ..) = self.verify_run(&run).await?;
        // Only pause and resume are permitted during execution. Resume changes
        // the task revision, not the work that this particular attempt was given.
        if task.revision != run.revision {
            let basis = self.tasks.basis(&run.task).await?;
            if basis.task.revision != task.revision
                || basis.facts(None, super::judge::now())?.brief() != run.brief
            {
                return Err(TaskError::Stale);
            }
        }
        self.verify_copy(&run, &project, false).await?;
        let live = execution::inspect(launch)
            .await
            .map_err(error)?
            .ok_or(TaskError::Stale)?;
        if live.finished
            || run.receipt.as_ref().is_some_and(|r| {
                r.address != live.address || r.created_ms != live.created_ms || r.pid != live.pid
            })
        {
            return Err(TaskError::Stale);
        }
        Ok(Some(guard))
    }

    /// `guard` is given back before the working copy is made. Without a `grant` the user starts it.
    pub(super) async fn prepare(
        self: &Arc<Self>,
        guard: MutexGuard<'_, ()>,
        host: &CodeHost,
        task: &Task,
        previous: Option<Run>,
        mut grant: Option<Grant>,
    ) -> Result<Run, TaskError> {
        if task.state != TaskState::Todo {
            return Err(error("Resume the task before starting it."));
        }
        if !self.before(task).await?.is_empty() {
            return Err(TaskError::Refused(
                "Finish the tasks that this one waits for first.",
            ));
        }
        for mut prior in self.pending().await? {
            self.reconcile(&mut prior).await?;
        }
        if !self.has_room().await? {
            return Err(TaskError::Refused(NO_ROOM));
        }
        let service = grant.as_ref().map(|grant| grant.service.clone());
        host.require_code_worker(service.as_ref()).await?;
        let (current, project, ready, github) = self.tasks.verified_task(&task.id).await?;
        if current.revision != task.revision {
            return Err(TaskError::Stale);
        }
        let mut basis = self.tasks.basis(&task.id).await?;
        if !basis.record.unread.is_empty() {
            return Err(TaskError::OtherBoki);
        }
        let mut token = [0u8; 16];
        getrandom::fill(&mut token).map_err(error)?;
        let thread = format!("code-{:032x}", u128::from_le_bytes(token));
        let facts = basis.facts(None, super::judge::now())?;
        let mut repaired = None;
        if let Some(grant) = &grant
            && grant.intent.step == AutoStep::SendBack
        {
            if basis.record.revision() != grant.intent.record {
                return Err(TaskError::Stale);
            }
            let request = format!("back-{thread}");
            let before = basis.record.clone();
            basis.record.send_back(&request, &facts)?;
            let version = before.candidate().cloned().ok_or(TaskError::Stale)?;
            repaired = Some((before, request, version));
        }
        let verdict = decide(&basis.record, &facts);
        if verdict.candidate.is_some() {
            return Err(TaskError::Refused("Send this version back first."));
        }
        if !verdict.allows(Step::Submit) {
            return Err(TaskError::Refused("This can’t be done with this task now."));
        }
        let base = self.base(&current, &project, github).await?;
        let given = match &previous {
            Some(old) => old.content(&basis, &self.bot, self.response_model(old).await?),
            None => None,
        };
        let begins_at = match &given {
            Some(given) if given.base == base => given.commit.clone(),
            _ => base.clone(),
        };
        // Nobody has decided about another base, or to begin without the work so far.
        if let Some((_, _, version)) = &repaired {
            if version.base != base {
                return Err(TaskError::Refused(
                    "The branch has moved since this version was made. Send it back yourself to go on from there.",
                ));
            }
            let (tools, project, version) = (self.tools(), project.clone(), version.clone());
            let is_there = blocking(move || {
                let git = checkout::git(&tools, &project, None)?;
                let root = project.root.as_ref();
                Ok(is_commit(&git, root, &version.commit)?)
            });
            if given.is_none() || !is_there.await? {
                return Err(TaskError::Refused(
                    "This version is not in the project folder, so it can’t be repaired there.",
                ));
            }
        }
        let more = self
            .instructions(&basis, &verdict, given.as_ref(), &project, &base)
            .await?;
        let path = self
            .root
            .canonicalize()
            .map_err(error)?
            .join("worktrees")
            .join(&thread);
        let mut run = Run {
            task: task.id.clone(),
            format: FORMAT,
            core: ready.core_id,
            common: project.common_dir.clone(),
            revision: task.revision,
            project_revision: project.revision,
            git_dir: PathBuf::new(),
            owner: None,
            launch: None,
            receipt: None,
            service: service.clone(),
            used: None,
            limit: None,
            attempt: basis.record.attempt(),
            brief: facts.brief(),
            told: basis.record.revision(),
            replaces: basis
                .record
                .candidates()
                .next_back()
                .map(|last| last.id.clone()),
            given,
            made: None,
            version: previous.as_ref().and_then(|r| r.version),
            report: Report {
                generation: previous.as_ref().map_or(1, |old| old.report.generation + 1),
                thread,
                checkout: path.to_str().ok_or(TaskError::NoRepository)?.into(),
                base,
                phase: Phase::Preparing,
                summary: "Preparing the working copy".into(),
                diff: String::new(),
                terminal: None,
            },
        };
        let Some(_live) = self.enter(&run.report.thread) else {
            return Err(TaskError::Stale);
        };
        // While this looked around, they can have asked for the checks again or for a review, and a
        // pass can have become too old.
        if let (Some(grant), Some((mut before, request, _))) = (&mut grant, repaired) {
            if self.checks.waits(&task.id).is_some()
                || self.checks.place(&task.id) == advance::Place::User
                || self.reviews.is_on(&task.id)
            {
                return Err(TaskError::Stale);
            }
            let facts = basis.facts(None, super::judge::now())?;
            let (check, rows) = before.send_back(&request, &facts)?;
            grant.checks.push(check);
            grant.rows.extend(rows);
        }
        // Commit the intent before creating a directory. Recovery never repeats a launch.
        let beside = match grant {
            None => (vec![], vec![]),
            Some(mut grant) => {
                grant.intent.request = run.report.thread.clone();
                grant.rows.push(grant.intent.row()?);
                (grant.checks, grant.rows)
            }
        };
        self.save_with(&mut run, previous.as_ref(), beside).await?;
        drop(guard);
        let tools = self.tools();
        let opened = blocking(move || checkout::open(&tools, &project, &path, &begins_at)).await;
        let _guard = self.gate.lock().await;
        let Some(mut run) = self.again(&run, Phase::Preparing).await? else {
            // It was stopped meanwhile.
            return self.load(&task.id).await?.ok_or(TaskError::Stale);
        };
        match opened {
            Err(e) => run.set(Phase::Failed, e.to_string()),
            Ok((dir, owner)) => {
                run.git_dir = dir;
                run.owner = Some(owner);
                run.set(Phase::Preparing, "Waiting for the Device");
                self.save(&mut run, None).await?;
                if let Err(e) = host
                    .start_code_thread(&run.report.thread, task, &more, service)
                    .await
                {
                    run.set(Phase::Uncertain, e.to_string());
                } else {
                    return Ok(run);
                }
            }
        }
        self.save(&mut run, None).await?;
        Ok(run)
    }

    pub(super) async fn reconcile(self: &Arc<Self>, run: &mut Run) -> Result<(), TaskError> {
        if !run.report.phase.is_open() || self.is_live(&run.report.thread) {
            return Ok(());
        }
        if run.report.phase != Phase::Collecting {
            let before = run.report.clone();
            let original = run.receipt.clone();
            if let Err(e) = self.observe(run).await {
                // What the user has stopped stays so until it is known to have ended.
                let phase = match run.report.phase {
                    Phase::Stopping => Phase::Stopping,
                    _ => Phase::Uncertain,
                };
                run.set(phase, e.to_string());
            }
            if run.report != before || run.receipt != original {
                self.save(run, None).await?
            }
        }
        // They begin once the gate is free.
        match run.report.phase {
            Phase::Collecting => self.collect(run),
            Phase::Stopped | Phase::Failed => self.show_unfinished(run),
            _ => {}
        }
        Ok(())
    }

    async fn observe(&self, run: &mut Run) -> Result<(), TaskError> {
        let thread = ThreadId::new(run.report.thread.as_str()).map_err(error)?;
        let tv = self
            .views
            .thread(&self.tenant, &self.owner, &thread)
            .await
            .map_err(error)?;
        let turns = self.turns(&thread).await?;
        let own = turns.first();
        let is_own = |turn: &TurnId| own.is_some_and(|own| own.turn.id == *turn);
        let running = tv.thread.running().is_some_and(|it| is_own(&it.turn));
        let queued = tv.thread.queue().iter().find(|it| is_own(&it.turn));
        let turn_open = running || queued.is_some();
        if let Some(launch) = &run.launch {
            match execution::inspect(launch).await.map_err(error)? {
                Some(mut receipt) => {
                    if let Some(old) = &run.receipt
                        && (old.address != receipt.address
                            || old.created_ms != receipt.created_ms
                            || old.pid != receipt.pid)
                    {
                        return Err(TaskError::BindingChanged);
                    }
                    run.report.terminal = Some(receipt.address.clone());
                    let finished = receipt.finished;
                    if !finished {
                        if run.report.phase == Phase::Stopping && !running {
                            execution::stop(launch, &receipt).await.map_err(error)?;
                            receipt.finished = true;
                            run.receipt = Some(receipt);
                        } else {
                            run.receipt = Some(receipt);
                            if run.report.phase != Phase::Stopping {
                                run.set(Phase::Running, "Worker running");
                            }
                            return Ok(());
                        }
                    } else {
                        run.receipt = Some(receipt);
                    }
                }
                None if running && run.receipt.is_none() => return Ok(()),
                None if turn_open => {
                    return Err(error(
                        "The Worker receipt is missing. Do not restart this task yet.",
                    ));
                }
                // The core forgets only terminals that have finished, after a day. One that it
                // does not list any more, or never made, cannot be at work.
                None => {
                    self.unused(run).await?;
                    if let Some(receipt) = &mut run.receipt {
                        receipt.finished = true;
                    }
                }
            }
        }
        if turn_open {
            if queued.is_some_and(|q| q.block.is_some()) {
                return Err(error(
                    "Execution is blocked. Check your model or stop this task.",
                ));
            }
            return Ok(());
        }
        let Some(end) = own.and_then(|own| own.end.as_ref()) else {
            if run.launch.is_some() && run.report.phase == Phase::Stopping {
                run.set(Phase::Stopped, "Stopped. The working copy is retained.");
                return Ok(());
            }
            return Err(error(
                "No confirmed execution. Stop to close this request without replaying it.",
            ));
        };
        // The agent wanted another turn for the rest of its work, and gets none.
        let is_unfinished = turns
            .iter()
            .any(|it| matches!(&it.turn.source, Source::Bot { thread: by, .. } if *by == thread));
        match &end.ending {
            Ending::Succeeded { .. }
                if !is_unfinished
                    && run
                        .receipt
                        .as_ref()
                        .is_some_and(|r| r.finished && r.exit_code == Some(0)) =>
            {
                run.set(Phase::Collecting, "Making a version of the changes");
            }
            Ending::Cancelled => {
                run.set(Phase::Stopped, "Stopped. The working copy is retained.");
            }
            ending => {
                if let Ending::Failed {
                    failure: Failure::Quota(quota),
                } = ending
                {
                    run.limit = limit_of(run.used.as_ref(), quota);
                }
                run.set(
                    Phase::Failed,
                    "The attempt did not succeed. Inspect the working copy.",
                );
            }
        }
        Ok(())
    }

    /// The end of a turn does not prove that its processes have left the working copy. Where a
    /// terminal says that its worker has ended, only the version still asks this.
    async fn unused(&self, run: &Run) -> Result<(), TaskError> {
        let dir = PathBuf::from(&run.report.checkout);
        blocking(move || checkout::idle(&dir)).await
    }

    /// Makes the version of a run that ended well, beside everything else.
    fn collect(self: &Arc<Self>, run: &Run) {
        let Some(live) = self.enter(&run.report.thread) else {
            return;
        };
        let (this, run) = (self.clone(), run.clone());
        tokio::spawn(async move {
            let _live = live;
            let ended = match this.submit(&run).await {
                Ok(()) => return,
                // Nothing would be different the next time.
                Err(why @ (TaskError::Refused(_) | TaskError::Stale)) if is_final(&why) => {
                    (Phase::Failed, why)
                }
                Err(why) => (Phase::Held, why),
            };
            let _guard = this.gate.lock().await;
            if let Ok(Some(mut run)) = this.again(&run, Phase::Collecting).await {
                run.set(ended.0, ended.1.to_string());
                let _ = this.save(&mut run, None).await;
            }
        });
    }

    /// Each step can be done again after a crash, and then gives the same.
    async fn submit(&self, run: &Run) -> Result<(), TaskError> {
        let made = match &run.made {
            Some(made) => made.clone(),
            None => {
                // Recovery enters here too. A temporary index still writes objects and refs.
                let basis = self.tasks.basis(&run.task).await?;
                let (task, project, ..) = self.verify_run(run).await?;
                let (tools, copy) = (self.tools(), run.clone());
                let (title, record) = (task.brief.title, basis.record);
                let (made, diff) = blocking(move || {
                    let dir = checkout::original(&copy)?;
                    let git = checkout::git(&tools, &project, Some(dir))?;
                    let made = candidate::make(&git, &copy, &title, record.candidates())?;
                    let diff = candidate::diff(&git, dir, &copy.report.base, &made.commit);
                    Ok((made, diff))
                })
                .await?;
                let _guard = self.gate.lock().await;
                let Some(mut run) = self.again(run, Phase::Collecting).await? else {
                    return Ok(());
                };
                run.made = Some(made.clone());
                run.report.diff = diff;
                self.save(&mut run, None).await?;
                made
            }
        };
        let (_, project, ..) = self.verify_run(run).await?;
        self.verify_copy(run, &project, true).await?;
        let _guard = self.gate.lock().await;
        let Some(mut run) = self.again(run, Phase::Collecting).await? else {
            return Ok(());
        };
        self.put_up(&run, made).await?;
        run.set(Phase::Ended, "");
        self.save(&mut run, None).await
    }

    /// The changes of a run that made no version, for the user to look at.
    fn show_unfinished(self: &Arc<Self>, run: &Run) {
        let Some(live) = self.enter(&run.report.thread) else {
            return;
        };
        let (this, run) = (self.clone(), run.clone());
        tokio::spawn(async move {
            let _live = live;
            let Ok(project) = this.tasks.basis(&run.task).await.map(|it| it.project) else {
                return;
            };
            let (tools, copy) = (this.tools(), run.clone());
            let diff = blocking(move || {
                let git = checkout::git(&tools, &project, Some(checkout::original(&copy)?))?;
                candidate::unfinished(&git, &copy)
            });
            let diff = diff.await;
            let _guard = this.gate.lock().await;
            if let Ok(Some(mut now)) = this.again(&run, run.report.phase).await {
                match diff {
                    Ok(diff) => now.report.diff = diff,
                    Err(why) => {
                        now.report.summary = format!("Cannot read the working copy. {why}");
                    }
                }
                let _ = this.save(&mut now, None).await;
            }
        });
    }

    pub(crate) async fn manage(
        self: &Arc<Self>,
        host: &CodeHost,
        id: &str,
        revision: u64,
        action: Action,
    ) -> Result<Option<Report>, TaskError> {
        // Boki is not closed half way through a start.
        let _starting = match action {
            Action::Start | Action::Retry(_) => Some(self.driver.start().await?),
            _ => None,
        };
        let guard = self.gate.lock().await;
        let task = self.tasks.task(id).await?;
        if revision != task.revision && !matches!(action, Action::Stop(_)) {
            return Err(TaskError::Stale);
        }
        let previous = self.load(id).await?;
        if let Action::Stop(seen) | Action::Retry(seen) | Action::Collect(seen) = action
            && !previous
                .as_ref()
                .is_some_and(|r| r.report.generation == seen)
        {
            return Err(TaskError::Stale);
        }
        let open = previous.as_ref().map(|r| r.report.phase.is_open());
        if action == Action::Start && open.is_none()
            || matches!(action, Action::Retry(_)) && open == Some(false)
        {
            let run = self.prepare(guard, host, &task, previous, None).await?;
            self.driver.nudge();
            return Ok(Some(run.report));
        }
        let Some(mut run) = previous else {
            return Ok(None);
        };
        let mut remembered = Ok(());
        if matches!(action, Action::Stop(_)) {
            // It can still end well, or has just done so. Its version is not for Boki to go on with.
            let stop = super::advance::Stop {
                candidate: None,
                run: Some(run.report.thread.clone()),
            };
            remembered = self.remember_stop(id, stop).await;
        }
        if matches!(action, Action::Stop(_)) && run.report.phase == Phase::Collecting {
            run.set(Phase::Stopped, "Stopped. The working copy is retained.");
            self.save(&mut run, None).await?;
        } else if matches!(action, Action::Stop(_)) && run.report.phase.is_active() {
            run.set(Phase::Stopping, "Stopping the Worker");
            self.save(&mut run, None).await?;
            let cancelled = host.stop_code_thread(&run.report.thread).await?;
            // Dispatch takes this same lock and requires Running. No submitted intent
            // means a cancelled queued turn cannot still launch, even if it has no Last.
            if run.launch.is_none() {
                run.set(Phase::Stopped, "Stopped before execution.");
                self.save(&mut run, None).await?;
            } else if !cancelled
                && let (Some(launch), Some(receipt)) = (&run.launch, &run.receipt)
                && execution::inspect(launch).await.map_err(error)?.is_some()
            {
                execution::stop(launch, receipt).await.map_err(error)?;
            }
        }
        if matches!(action, Action::Collect(_)) && run.report.phase == Phase::Held {
            self.verify_run(&run).await?;
            checkout::original(&run)?;
            run.set(Phase::Collecting, "Making a version of the changes");
            // The user can have corrected the files since.
            run.made = None;
            self.save(&mut run, None).await?;
        }
        self.reconcile(&mut run).await?;
        remembered.map(|()| Some(run.report))
    }

    pub(crate) async fn project(
        self: &Arc<Self>,
        query: crate::tasks::TaskQuery,
    ) -> Result<crate::tasks::TaskView, TaskError> {
        let ready = self.tasks.dependencies().readable().await?;
        let guard = self.gate.lock().await;
        self.tasks.dependencies().still_current(&ready)?;
        let mut active = vec![];
        let mut approval_owners = BTreeMap::new();
        let mut approval_projects = BTreeMap::new();
        let (mut phases, mut others) = (BTreeMap::new(), vec![]);
        let mut generations = BTreeMap::new();
        let index = if query.approvals_only { ACTIVE } else { "runs" };
        for id in keys(&*self.db, &self.tenant, AREA, index, "").await? {
            let mut run = match self.load(&id).await {
                Ok(Some(run)) => run,
                Ok(None) => continue,
                Err(TaskError::OtherBoki) => {
                    others.push(id);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if !query.approvals_only {
                self.reconcile(&mut run).await?;
            }
            if run.report.phase.is_active() {
                active.push((run.task.clone(), run.revision, run.report.generation));
            }
            if run.report.phase == Phase::Running
                && let Some(launch) = &run.launch
                && launch.core_id == ready.core_id
                && launch.socket == ready.socket
                && let Some((task, project)) = self.approval_project(&run, &ready).await?
            {
                approval_projects.insert(project.id.clone(), project);
                approval_owners.insert(
                    run.report.thread.clone(),
                    crate::tasks::ApprovalOwner {
                        task,
                        identity: ready.identity,
                        attempt: launch.attempt.clone(),
                    },
                );
            }
            generations.insert(id.clone(), run.report.generation);
            phases.insert(id, run.report.phase);
        }
        drop(guard);
        // A slow or unavailable unrelated repository must not hide a pending approval.
        // Actual approval always rechecks the task, project, live attempt and worktree.
        if query.approvals_only {
            self.tasks.dependencies().still_current(&ready)?;
            return Ok(crate::tasks::TaskView {
                approval_owners,
                projects: approval_projects.into_values().collect(),
                ..Default::default()
            });
        }
        let (stages, unread) = self.stages(phases.keys()).await?;
        let mut view = self.tasks.with_runs(&ready, query, phases, stages).await?;
        for task in &view.tasks {
            let generation = generations.get(&task.id).copied().unwrap_or(0);
            let Some(project) = view.projects.iter().find(|it| it.id == task.project) else {
                continue;
            };
            let queued = self.tasks.queued(project, task, generation).await?;
            if task.state == TaskState::Todo && queued.on {
                view.queued.insert(task.id.clone());
            }
        }
        view.active = active;
        view.approval_owners = approval_owners;
        others.extend(unread);
        view.other_runs = others;
        Ok(view)
    }

    // This is only the local association. Approving separately checks the current remote
    // permissions, attempt and checkout.
    async fn approval_project(
        &self,
        run: &Run,
        ready: &crate::tasks::Ready,
    ) -> Result<Option<(Task, Project)>, TaskError> {
        let task = match self.tasks.task(&run.task).await {
            Ok(task) => task,
            Err(TaskError::NoTask | TaskError::NeedsNewerBoki) => return Ok(None),
            Err(error) => return Err(error),
        };
        let project = match self.tasks.project(&task.project).await {
            Ok(project) => project,
            Err(TaskError::NoProject | TaskError::NeedsNewerBoki) => return Ok(None),
            Err(error) => return Err(error),
        };
        let bound = project.core_id.as_deref() == Some(ready.core_id.as_str())
            && project.revision == run.project_revision
            && project.common_dir == run.common
            && project
                .binding
                .as_ref()
                .is_some_and(|binding| binding.account_id == ready.account_id);
        Ok(bound.then_some((task, project)))
    }

    /// What a crash has left. The checks first: their processes may still be there.
    pub(crate) async fn recover(self: &Arc<Self>) -> Result<(), TaskError> {
        let this = self.clone();
        tokio::spawn(async move {
            if this.settle_left().await.is_err() {
                log::warn!("A delivery that broke off was not looked at");
            }
            // A task can wait for the one that it was of.
            this.driver.nudge();
        });
        self.recover_checks().await?;
        self.recover_reviews(None).await?;
        let _guard = self.gate.lock().await;
        for run in self.pending().await? {
            if run.report.phase == Phase::Collecting {
                self.collect(&run);
            }
        }
        Ok(())
    }
}

/// Whether the content itself is refused. Everything else can be put right in the working copy, or
/// goes away.
fn is_final(why: &TaskError) -> bool {
    match why {
        TaskError::Refused(why) => [
            candidate::NO_CHANGES,
            crate::tasks::SAME_AGAIN,
            super::judge::OTHER_BRIEF,
        ]
        .contains(why),
        TaskError::Stale => true,
        _ => false,
    }
}
