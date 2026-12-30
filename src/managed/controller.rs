use super::{Action, Phase, Report, checkout};
use crate::bridge::PersonalHostBridge;
use crate::execution::{self, Launch, Receipt};
use crate::rows::{json_change, keys};
use crate::tasks::{Task, TaskAction, TaskError, TaskState, TaskStore};
use byok_bot_collaboration::{PersonId, ThreadId, rules::Ending, views::Views};
use byok_kernel::TenantId;
use byok_store::{
    SqliteStore,
    runs::{Place, RunStore, write_rows},
};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::{Mutex, MutexGuard};

const AREA: &str = "boki.code_run";
const ARCHIVE: &str = "boki.code_previous";
const ACTIVE: &str = "active";
const THREAD: &str = "thread";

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
    pub core: String,
    pub launch: Option<Launch>,
    pub receipt: Option<Receipt>,
    /// Git evidence is intact. Only a transient dependency check is outstanding.
    pending_check: Option<String>,
    #[serde(skip)]
    version: Option<u64>,
}

impl Run {
    pub fn active(&self) -> bool {
        matches!(
            self.report.phase,
            Phase::Preparing | Phase::Running | Phase::Stopping | Phase::Uncertain
        )
    }
    /// The worker has ended, but Git cannot read what it left. Only a result can be checked again.
    fn unread(&mut self, result: Phase, why: &TaskError) {
        match result {
            Phase::Review => {
                self.pending_check = Some(why.to_string());
                self.set(
                    Phase::Failed,
                    format!("Cannot verify the working copy. Refresh or retry. {why}"),
                );
            }
            ended => self.set(ended, format!("Cannot read the working copy. {why}")),
        }
    }
    pub fn set(&mut self, phase: Phase, why: impl Into<String>) {
        self.report.phase = phase;
        self.report.summary = why.into();
    }
}

pub(crate) struct Controller {
    pub(super) tasks: TaskStore,
    db: Arc<SqliteStore>,
    pub(super) tenant: TenantId,
    pub(super) views: Views,
    pub(super) owner: PersonId,
    root: PathBuf,
    pub(super) gate: Mutex<()>,
}

impl Controller {
    pub(crate) fn new(
        tasks: TaskStore,
        db: Arc<SqliteStore>,
        tenant: TenantId,
        views: Views,
        owner: PersonId,
        root: PathBuf,
    ) -> Self {
        Self {
            tasks,
            db,
            tenant,
            views,
            owner,
            root,
            gate: Mutex::new(()),
        }
    }
    pub(super) async fn load(&self, id: &str) -> Result<Option<Run>, TaskError> {
        let Some(r) = self.db.load_row(&self.tenant, AREA, id).await? else {
            return Ok(None);
        };
        let mut run: Run = serde_json::from_str(&r.value).map_err(|_| TaskError::NeedsNewerBoki)?;
        if run.format != 1 || run.task != id {
            return Err(TaskError::NeedsNewerBoki);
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
    pub(super) async fn save(
        &self,
        run: &mut Run,
        previous: Option<&Run>,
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
        if run.active() {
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
        write_rows(&*self.db, &self.tenant, vec![], changes).await?;
        run.version = Some(run.version.unwrap_or(0) + 1);
        Ok(())
    }
    async fn pending(&self) -> Result<Vec<String>, TaskError> {
        Ok(keys(&*self.db, &self.tenant, AREA, ACTIVE, "").await?)
    }
    pub(crate) async fn active(&self) -> Result<Option<super::Active>, TaskError> {
        let _guard = self.gate.lock().await;
        let pending = self.pending().await?;
        match pending.as_slice() {
            [] => Ok(None),
            [id] => {
                let run = self
                    .load(id)
                    .await?
                    .filter(|r| r.active())
                    .ok_or(TaskError::Stale)?;
                Ok(Some((run.task, run.revision, run.report.generation)))
            }
            _ => Err(TaskError::Stale),
        }
    }

    pub(crate) async fn before_change(
        &self,
        action: &TaskAction,
    ) -> Result<MutexGuard<'_, ()>, TaskError> {
        let guard = self.gate.lock().await;
        match action {
            TaskAction::Change { task, .. }
                if self.load(task).await?.is_some_and(|r| r.active()) =>
            {
                return Err(error("Stop this attempt before editing the task."));
            }
            TaskAction::Rebind { .. } if !self.pending().await?.is_empty() => {
                return Err(error(
                    "Wait for the running task before moving the project.",
                ));
            }
            _ => {}
        }
        Ok(guard)
    }

    pub(super) async fn verify_launch(&self, run: &Run) -> Result<PathBuf, TaskError> {
        let (task, project, ready, base) = self.tasks.verified_task(&run.task).await?;
        if task.revision != run.revision
            || task.state != TaskState::Todo
            || ready.core_id != run.core
            || project.revision != run.project_revision
            || project.common_dir != run.common
            || base != run.report.base
        {
            return Err(TaskError::BindingChanged);
        }
        Ok(ready.socket)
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
        self.verify_launch(&run).await?;
        checkout::verify(&run)?;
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

    async fn prepare(
        &self,
        host: &PersonalHostBridge,
        task: &Task,
        previous: Option<&Run>,
    ) -> Result<Run, TaskError> {
        if task.state != TaskState::Todo {
            return Err(error("Resume the task before starting it."));
        }
        if !task.dependencies.is_empty() {
            return Err(error(
                "Resolve this task’s dependencies before starting it.",
            ));
        }
        for id in self.pending().await? {
            if let Some(mut prior) = self.load(&id).await? {
                self.reconcile(&mut prior).await?;
                if prior.active() {
                    return Err(error(
                        "Another managed task is running or needs reconciliation.",
                    ));
                }
            }
        }
        host.require_code_worker().await?;
        let (current, project, ready, base) = self.tasks.verified_task(&task.id).await?;
        if current.revision != task.revision {
            return Err(TaskError::Stale);
        }
        let mut token = [0u8; 16];
        getrandom::fill(&mut token).map_err(error)?;
        let thread = format!("code-{:032x}", u128::from_le_bytes(token));
        let path = self
            .root
            .canonicalize()
            .map_err(error)?
            .join("worktrees")
            .join(&thread);
        let mut run = Run {
            task: task.id.clone(),
            format: 1,
            core: ready.core_id,
            common: project.common_dir,
            revision: task.revision,
            project_revision: project.revision,
            git_dir: PathBuf::new(),
            launch: None,
            receipt: None,
            pending_check: None,
            version: previous.and_then(|r| r.version),
            report: Report {
                generation: previous.map_or(1, |old| old.report.generation + 1),
                thread,
                checkout: path.to_str().ok_or(TaskError::NoRepository)?.into(),
                base,
                phase: Phase::Preparing,
                summary: "Preparing the working copy".into(),
                diff: String::new(),
                check: String::new(),
                terminal: None,
            },
        };
        // Commit the intent before creating a directory. Recovery never repeats a launch.
        self.save(&mut run, previous).await?;
        let planned = run.clone();
        let result = tokio::task::spawn_blocking(move || checkout::create(&project.root, &planned))
            .await
            .map_err(error)?;
        match result {
            Err(e) => run.set(Phase::Failed, e.to_string()),
            Ok(dir) => {
                run.git_dir = dir;
                run.set(Phase::Preparing, "Waiting for the Device");
                self.save(&mut run, None).await?;
                if let Err(e) = host.start_code_thread(&run.report.thread, task).await {
                    run.set(Phase::Uncertain, e.to_string());
                } else {
                    return Ok(run);
                }
            }
        }
        self.save(&mut run, None).await?;
        Ok(run)
    }

    async fn reconcile(&self, run: &mut Run) -> Result<(), TaskError> {
        if !run.active() {
            return Ok(());
        }
        let before = run.report.clone();
        let original = run.receipt.clone();
        if let Err(e) = self.observe(run).await {
            run.set(Phase::Uncertain, e.to_string());
        }
        if run.report != before || run.receipt != original {
            self.save(run, None).await?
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
        let turn_open = tv.thread.running().is_some() || tv.thread.next().is_some();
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
                        if run.report.phase == Phase::Stopping && tv.thread.running().is_none() {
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
                None if tv.thread.running().is_some() && run.receipt.is_none() => return Ok(()),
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
            if tv.thread.next().is_some_and(|q| q.block.is_some()) {
                return Err(error(
                    "Execution is blocked. Check your model or stop this task.",
                ));
            }
            return Ok(());
        }
        let Some(last) = tv.thread.last() else {
            if run.launch.is_some() && run.report.phase == Phase::Stopping {
                run.set(Phase::Stopped, "Stopped. The working copy is retained.");
                return Ok(());
            }
            return Err(error(
                "No confirmed execution. Stop to close this request without replaying it.",
            ));
        };
        let result = match &last.ending {
            Ending::Succeeded { .. }
                if run
                    .receipt
                    .as_ref()
                    .is_some_and(|r| r.finished && r.exit_code == Some(0)) =>
            {
                Phase::Review
            }
            Ending::Cancelled => Phase::Stopped,
            _ => Phase::Failed,
        };
        self.unused(run).await?;
        // The remote target can move independently of a worker's exit, and a working copy can be
        // unreadable. Neither may hold the device's only background slot forever.
        if let Err(e) = self.collect(run, result).await {
            run.unread(result, &e);
            return Ok(());
        }
        self.check_candidate(run).await;
        Ok(())
    }

    /// Ending a turn does not prove that its processes have left the working copy.
    async fn unused(&self, run: &Run) -> Result<(), TaskError> {
        let dir = PathBuf::from(&run.report.checkout);
        tokio::task::spawn_blocking(move || checkout::idle(&dir))
            .await
            .map_err(error)?
    }

    async fn check_candidate(&self, run: &mut Run) {
        run.pending_check = None;
        if run.report.phase != Phase::Review {
            return;
        }
        match self.verify_launch(run).await {
            Ok(_) => {}
            Err(TaskError::BindingChanged | TaskError::Stale) => {
                run.set(
                    Phase::Failed,
                    "The candidate no longer matches its original target.",
                );
                run.report.check.push_str(" · Stale candidate");
            }
            Err(e) => {
                run.pending_check = Some(e.to_string());
                run.set(
                    Phase::Failed,
                    format!("Verification pending. Refresh to check again. {e}"),
                );
            }
        }
    }

    async fn collect(&self, run: &mut Run, phase: Phase) -> Result<(), TaskError> {
        let copy = run.clone();
        let (diff, check, ok) = tokio::task::spawn_blocking(move || checkout::changes(&copy))
            .await
            .map_err(error)??;
        run.report.diff = diff;
        run.report.check = check;
        match phase {
            Phase::Review if ok => run.set(
                Phase::Review,
                "Git checks only. Project tests and independent review are still required.",
            ),
            Phase::Review => run.set(Phase::Failed, "No changes or the Git check failed."),
            Phase::Stopped => run.set(Phase::Stopped, "Stopped. The working copy is retained."),
            _ => run.set(
                Phase::Failed,
                "The attempt did not succeed. Inspect the working copy.",
            ),
        }
        Ok(())
    }

    pub(crate) async fn manage(
        &self,
        host: &PersonalHostBridge,
        id: &str,
        revision: u64,
        action: Action,
    ) -> Result<Option<Report>, TaskError> {
        let _guard = self.gate.lock().await;
        let task = self.tasks.task(id).await?;
        if revision != task.revision && !matches!(action, Action::Stop(_)) {
            return Err(TaskError::Stale);
        }
        let previous = self.load(id).await?;
        if let Action::Stop(seen) | Action::Retry(seen) = action
            && !previous
                .as_ref()
                .is_some_and(|r| r.report.generation == seen)
        {
            return Err(TaskError::Stale);
        }
        if action == Action::Start && previous.is_none()
            || matches!(action, Action::Retry(_)) && previous.as_ref().is_some_and(|r| !r.active())
        {
            let run = self.prepare(host, &task, previous.as_ref()).await?;
            return Ok(Some(run.report));
        }
        let Some(mut run) = previous else {
            return Ok(None);
        };
        if matches!(action, Action::Stop(_)) && run.active() {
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
        if run.active() {
            self.reconcile(&mut run).await?
        } else if run.report.phase == Phase::Review || run.pending_check.is_some() {
            let old = run.report.clone();
            if let Err(e) = self.collect(&mut run, Phase::Review).await {
                run.unread(Phase::Review, &e);
                if run.report != old {
                    self.save(&mut run, None).await?;
                }
                return Ok(Some(run.report));
            }
            let read_before = !old.check.is_empty();
            if read_before && (old.check != run.report.check || old.diff != run.report.diff) {
                run.set(
                    Phase::Failed,
                    "The working copy changed after verification. Previous evidence is stale.",
                );
            }
            self.check_candidate(&mut run).await;
            if run.report != old {
                self.save(&mut run, None).await?;
            }
        }
        Ok(Some(run.report))
    }
}

impl Controller {
    pub(crate) async fn project(
        &self,
        query: crate::tasks::TaskQuery,
    ) -> Result<crate::tasks::TaskView, TaskError> {
        let _guard = self.gate.lock().await;
        self.tasks.dependencies().readable().await?;
        let mut active = None;
        let mut phases = std::collections::BTreeMap::new();
        for id in keys(&*self.db, &self.tenant, AREA, "runs", "").await? {
            if let Some(mut run) = self.load(&id).await? {
                if run.active() {
                    self.reconcile(&mut run).await?;
                }
                if run.active() {
                    active = Some((run.task.clone(), run.revision, run.report.generation));
                }
                phases.insert(id, (run.revision, run.report.phase));
            }
        }
        let mut view = self.tasks.with_phases(query, phases).await?;
        view.active = active;
        Ok(view)
    }
}
