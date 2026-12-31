use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use byok_kernel::TenantId;
use byok_store::runs::{Place, RowChange, RowCheck, RunStore as _, write_rows};
use byok_store::{SqliteStore, StoreError, Versioned};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::queue::ALLOWANCE;
use super::rules::{PROJECTS, RULES};
use super::*;
use crate::board::sha256_hex;
use crate::git;
use crate::rows::{MAX_CAS_RETRIES, json_change, keys};

const REGISTRY: &str = "boki.project_registry";
const PROJECT_FORMAT: u32 = 3;
const TASK_FORMAT: u32 = 2;
const RULES_FORMAT: u32 = 7;
const ALLOWANCE_FORMAT: u32 = 2;
const TASKS: &str = "boki.task";
const SOURCES: &str = "boki.task_source";
const REQUESTS: &str = "boki.task_request";

pub(super) const ALL: &str = "all";
pub(super) const PROJECT: &str = "project";

/// The format of the rows that this build writes, and the newest one that it reads. Any new field
/// or state needs the next number: an older Boki would drop the one and fail at the other.
const FORMAT: u32 = 1;
/// The room between two tasks that begin a millisecond apart.
const GAP: u64 = 1 << 20;
const REQUEST_MAX: usize = 128;

#[derive(Deserialize)]
struct Format {
    format: u32,
}

#[derive(Serialize)]
struct Row<'a, T> {
    format: u32,
    #[serde(flatten)]
    value: &'a T,
}

/// The newest task that a source has made.
#[derive(Serialize, Deserialize)]
struct Made {
    task: String,
}

#[derive(Serialize, Deserialize)]
struct Request {
    /// The digest of the action. A later Boki may word an action differently. Then a repeat from
    /// before the update is refused, and never done twice.
    input: String,
    done: TaskDone,
}

/// What a command comes to, given the rows that it read.
pub(super) struct Decision {
    pub done: TaskDone,
    pub checks: Vec<RowCheck>,
    pub rows: Vec<RowChange>,
}

/// The rows of projects and tasks. Only [`crate::bridge::PersonalHostBridge`] has one.
#[derive(Clone)]
pub struct TaskStore {
    deps: Dependencies,
    pub(crate) store: Arc<SqliteStore>,
    pub(crate) tenant: TenantId,
    /// The largest order that this run has given to a new task.
    last: Arc<AtomicU64>,
}

impl TaskStore {
    pub fn new(store: Arc<SqliteStore>, tenant: TenantId) -> Self {
        Self::new_with_socket(store, tenant, None, PathBuf::from("gh"))
    }

    pub fn new_with_socket(
        store: Arc<SqliteStore>,
        tenant: TenantId,
        socket: Option<CoreSocket>,
        gh: PathBuf,
    ) -> Self {
        Self {
            deps: Dependencies::new(socket, gh),
            store,
            tenant,
            last: Arc::default(),
        }
    }

    /// In place of the environment of this process, for `git` and `gh`. For tests.
    #[cfg(target_os = "macos")]
    pub(crate) fn with_environment(
        mut self,
        environment: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    ) -> Self {
        self.deps.tools = Arc::new(crate::command::Tools::new(environment));
        self
    }

    pub fn dependencies(&self) -> &Dependencies {
        &self.deps
    }

    pub async fn command(&self, command: TaskCommand, now: u64) -> Result<TaskDone, TaskError> {
        let TaskCommand { request, action } = command;
        if request.is_empty()
            || request.len() > REQUEST_MAX
            || !request.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(TaskError::Refused("This request has no usable id."));
        }
        let input = digest(&action)?;
        let ready = match action.needs_access() {
            true => Some(self.deps.require().await?),
            false => None,
        };
        for _ in 0..MAX_CAS_RETRIES {
            let decided = match &ready {
                Some(ready) => self.decide(&request, &action, now, ready).await,
                None => self.switch(&action).await,
            };
            // Read last: the same request may have been written while this one was decided, and
            // then its own change is what makes this one look stale.
            if let Some(known) = self.load::<Request>(REQUESTS, &request).await? {
                return if known.value.input == input {
                    Ok(known.value.done)
                } else {
                    Err(TaskError::RequestReused)
                };
            }
            let Decision {
                done,
                checks,
                mut rows,
            } = match decided {
                Err(TaskError::Store(StoreError::Conflict)) => continue,
                decided => decided?,
            };
            let known = Request {
                input: input.clone(),
                done,
            };
            rows.push(row(REQUESTS, &request, None, &known, vec![])?);
            match write_rows(&*self.store, &self.tenant, checks, rows).await {
                Ok(()) => return Ok(known.done),
                Err(StoreError::Conflict) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(StoreError::Conflict.into())
    }

    pub async fn search(&self) -> Result<Vec<TaskSearchItem>, TaskError> {
        let ready = self.deps.readable().await?;
        let (tasks, _) = self.tasks(ALL, "").await?;
        let (projects, _) = self.list::<Project>(PROJECTS, ALL, "").await?;
        let projects: std::collections::BTreeMap<_, _> = projects
            .into_iter()
            .map(project)
            .map(|p| {
                let label = p.binding.map_or_else(|| p.root.clone(), |b| b.full_name);
                (p.id, label)
            })
            .collect();
        let found = tasks
            .into_iter()
            .filter_map(|task| {
                Some(TaskSearchItem {
                    id: task.id,
                    title: task.brief.title,
                    project: projects.get(&task.project)?.clone(),
                })
            })
            .collect();
        self.deps.still_current(&ready)?;
        Ok(found)
    }

    pub async fn view(&self, query: TaskQuery) -> Result<TaskView, TaskError> {
        let ready = self.deps.readable().await?;
        self.with_runs(&ready, query, Default::default(), Default::default())
            .await
    }

    pub(crate) async fn with_runs(
        &self,
        ready: &Ready,
        query: TaskQuery,
        phases: std::collections::BTreeMap<String, crate::managed::Phase>,
        stages: std::collections::BTreeMap<String, Stage>,
    ) -> Result<TaskView, TaskError> {
        self.deps.still_current(ready)?;
        let (index, group) = match &query.project {
            Some(project) => (PROJECT, project.as_str()),
            None => (ALL, ""),
        };
        let (mut tasks, newer_tasks) = self.tasks(index, group).await?;
        // After the tasks, so that the project of each one is among them.
        let (projects, newer_projects) = self.projects().await?;
        if let Some(id) = &query.project
            && !projects.iter().any(|project| &project.id == id)
            && !newer_projects.contains(id)
        {
            return Err(TaskError::NoProject);
        }
        let mut automatic = std::collections::BTreeMap::new();
        let mut starts = std::collections::BTreeMap::new();
        let mut chief = std::collections::BTreeMap::new();
        for project in &projects {
            automatic.insert(project.id.clone(), self.automatic(project).await?);
            starts.insert(project.id.clone(), self.allowance(project).await?);
            chief.insert(project.id.clone(), self.tells_chief(project).await?);
        }
        let bound: Vec<_> = projects
            .iter()
            .filter(|project| project.binding.is_some())
            .cloned()
            .collect();
        let projects_needing_verification = stream::iter(bound)
            .map(|project| {
                let ready = ready.clone();
                async move {
                    match self.verify(&ready, &project, None).await {
                        Ok(_) => Ok(None),
                        Err(error @ TaskError::Dependency(_)) => Err(error),
                        Err(_) => Ok(Some(project.id)),
                    }
                }
            })
            .buffer_unordered(4)
            .try_filter_map(|id| std::future::ready(Ok(id)))
            .try_collect()
            .await?;
        let mut totals = TaskTotals::default();
        for task in &tasks {
            let (phase, stage) = (phases.get(&task.id), stages.get(&task.id));
            *match Column::of(task.state, phase.copied(), stage.copied()) {
                Column::Todo => &mut totals.todo,
                Column::Working => &mut totals.working,
                Column::Review => &mut totals.review,
                Column::Done => &mut totals.done,
                Column::Paused => &mut totals.paused,
                Column::Cancelled => &mut totals.cancelled,
            } += 1;
        }
        tasks.retain(|task| {
            query.state.is_none_or(|state| state == task.state)
                && query
                    .after
                    .as_ref()
                    .is_none_or(|after| cursor(task) > *after)
        });
        let limit = query.limit.clamp(1, PAGE_MAX);
        let next = (tasks.len() > limit).then(|| cursor(&tasks[limit - 1]));
        tasks.truncate(limit);
        self.deps.still_current(ready)?;
        Ok(TaskView {
            phases,
            stages,
            active: vec![],
            automatic,
            pause: self.paused().await?,
            chief,
            starts,
            queued: BTreeSet::new(),
            approval_owners: Default::default(),
            projects,
            projects_needing_verification,
            tasks,
            next,
            totals,
            newer_projects,
            newer_tasks,
            other_runs: vec![],
        })
    }

    async fn decide(
        &self,
        request: &str,
        action: &TaskAction,
        now: u64,
        ready: &Ready,
    ) -> Result<Decision, TaskError> {
        let project_id = match action {
            TaskAction::Register { folder, target } => {
                let preview = self.inspect(ready, folder, None, target.as_deref()).await?;
                return self.register(request, preview, None, now).await;
            }
            TaskAction::Confirm { project } => {
                self.confirm(ready, project).await?;
                return self.register(request, project.clone(), None, now).await;
            }
            TaskAction::Rebind {
                project,
                revision,
                confirmed,
            } => {
                self.confirm(ready, confirmed).await?;
                return self
                    .register(request, confirmed.clone(), Some((project, *revision)), now)
                    .await;
            }
            TaskAction::Create { project, .. }
            | TaskAction::Rules { project, .. }
            | TaskAction::Automatic { project, .. }
            | TaskAction::TellChief { project, .. }
            | TaskAction::AllowStarts { project, .. } => project.clone(),
            TaskAction::Change { task, .. } | TaskAction::Queue { task, .. } => {
                self.task(task).await?.project
            }
            TaskAction::PauseAll { .. } => return self.switch(action).await,
        };
        let owner = self.project(&project_id).await?;
        self.verify(ready, &owner, None).await?;
        let mut decision = match action {
            TaskAction::Register { .. }
            | TaskAction::Confirm { .. }
            | TaskAction::Rebind { .. } => unreachable!(),
            TaskAction::Create {
                project,
                brief,
                source,
                parent,
            } => {
                let task = Task {
                    // The request makes one task, so its id is as good as a random one.
                    id: format!("task-{}", &sha256_hex(request.as_bytes())[..32]),
                    project: project.clone(),
                    brief: brief.clone().checked()?,
                    source: match source {
                        None => None,
                        Some(Source::Message { thread, message }) => {
                            if [thread, message]
                                .iter()
                                .any(|id| id.is_empty() || id.len() > ID_MAX)
                            {
                                return Err(TaskError::Refused(
                                    "Boki can’t tell which message this is from.",
                                ));
                            }
                            Some(Source::Message {
                                thread: thread.clone(),
                                message: message.clone(),
                            })
                        }
                        Some(Source::GitHub(selected)) => Some(Source::GitHub(
                            self.deps
                                .github_object(ready, &owner, selected.number)
                                .await?,
                        )),
                    },
                    parent: parent.clone(),
                    dependencies: BTreeSet::new(),
                    order: 0,
                    state: TaskState::Todo,
                    pause_reason: String::new(),
                    created_at: now,
                    updated_at: now,
                    revision: 1,
                };
                self.create(task, now).await
            }
            TaskAction::Change {
                task,
                revision,
                change,
            } => self.change(task, *revision, change.clone(), now).await,
            TaskAction::Rules {
                project,
                revision,
                rules,
            } => self.set_rules(project, *revision, rules.clone()).await,
            TaskAction::Automatic { .. }
            | TaskAction::TellChief { .. }
            | TaskAction::PauseAll { .. }
            | TaskAction::AllowStarts { .. }
            | TaskAction::Queue { .. } => self.switch(action).await,
        }?;
        decision.checks.push(RowCheck {
            area: PROJECTS.into(),
            key: project_id,
            revision: owner.revision,
        });
        Ok(decision)
    }

    async fn set_rules(
        &self,
        project: &str,
        revision: u64,
        rules: Rules,
    ) -> Result<Decision, TaskError> {
        let rules = rules.checked()?;
        let known = match self.rules(project).await? {
            StoredRules::Newer => return Err(TaskError::NeedsNewerBoki),
            known => known.revision(),
        };
        if known != revision {
            return Err(TaskError::Stale);
        }
        let before = (known > 0).then_some(known);
        Ok(Decision {
            rows: vec![row(RULES, project, before, &rules, vec![])?],
            checks: vec![],
            done: TaskDone {
                id: project.to_owned(),
                revision: known + 1,
                created: before.is_none(),
            },
        })
    }

    /// Those of another format are no error, because everything else about the project goes on.
    pub async fn rules(&self, project: &str) -> Result<StoredRules, TaskError> {
        let Some(row) = self.store.load_row(&self.tenant, RULES, project).await? else {
            return Ok(StoredRules::None);
        };
        let Format { format } = serde_json::from_str(&row.value).map_err(broken)?;
        // What the older ones lack has a true default at its type. No released build wrote format 2.
        if !matches!(format, 1 | 3 | 5 | 6 | RULES_FORMAT) {
            return Ok(StoredRules::Newer);
        }
        let rules = serde_json::from_str(&row.value).map_err(broken)?;
        Ok(StoredRules::Rules(Rules {
            revision: row.revision,
            ..rules
        }))
    }

    pub fn evidence(&self) -> EvidenceStore {
        EvidenceStore::new(self.store.clone(), self.tenant.clone())
    }

    /// As it is stored, without asking anybody else.
    pub async fn basis(&self, task: &str) -> Result<Basis, TaskError> {
        // The record first: what comes in behind it makes a commit on it fail.
        let record = self.evidence().record(task).await?;
        let task = self.task(task).await?;
        Ok(Basis {
            project: self.project(&task.project).await?,
            rules: self.rules(&task.project).await?,
            record,
            task,
        })
    }

    /// The oldest first, and the ids of those that need a newer Boki.
    pub(super) async fn projects(&self) -> Result<(Vec<Project>, Vec<String>), TaskError> {
        let (rows, newer) = self.list::<Project>(PROJECTS, ALL, "").await?;
        Ok((rows.into_iter().map(project).collect(), newer))
    }

    pub(crate) async fn project(&self, id: &str) -> Result<Project, TaskError> {
        self.load::<Project>(PROJECTS, id)
            .await?
            .map(project)
            .ok_or(TaskError::NoProject)
    }

    pub async fn remotes(&self, folder: &str) -> Result<Vec<String>, TaskError> {
        let ready = self.deps.readable().await?;
        let (root, common_dir) = Self::local_repository(folder).await?;
        let names = self.deps.remotes((&root, &common_dir)).await?;
        self.deps.still_current(&ready)?;
        Ok(names)
    }

    async fn local_repository(folder: &str) -> Result<(String, String), TaskError> {
        let folder = folder.to_owned();
        tokio::task::spawn_blocking(move || repository(&folder))
            .await
            .map_err(|e| StoreError::Backend(e.into()))?
    }

    pub async fn preview(
        &self,
        folder: &str,
        remote: Option<&str>,
        target: Option<&str>,
    ) -> Result<Project, TaskError> {
        let ready = self.deps.require().await?;
        self.inspect(&ready, folder, remote, target).await
    }

    async fn inspect(
        &self,
        ready: &Ready,
        folder: &str,
        remote: Option<&str>,
        target: Option<&str>,
    ) -> Result<Project, TaskError> {
        let (root, common_dir) = Self::local_repository(folder).await?;
        let (binding, target) = self
            .deps
            .repository(ready, (&root, &common_dir), remote, target)
            .await?;
        Ok(Project {
            id: String::new(),
            revision: 0,
            created_at: 0,
            root,
            common_dir,
            core_id: Some(ready.core_id.clone()),
            binding: Some(binding),
            target: Some(target),
        })
    }

    async fn confirm(&self, ready: &Ready, preview: &Project) -> Result<(), TaskError> {
        let binding = preview.binding.as_ref().ok_or(TaskError::BindingChanged)?;
        let actual = self
            .inspect(
                ready,
                &preview.root,
                Some(&binding.remote),
                preview.target.as_deref(),
            )
            .await?;
        if &actual != preview {
            return Err(TaskError::BindingChanged);
        }
        Ok(())
    }

    async fn verify(
        &self,
        ready: &Ready,
        bound: &Project,
        target: Option<&str>,
    ) -> Result<String, TaskError> {
        let expected = bound.binding.as_ref().ok_or(TaskError::BindingChanged)?;
        let current = self
            .inspect(
                ready,
                &bound.root,
                Some(&expected.remote),
                target.or(bound.target.as_deref()),
            )
            .await?;
        if !same_binding(bound, &current) {
            return Err(TaskError::BindingChanged);
        }
        Ok(current.binding.ok_or(TaskError::BindingChanged)?.base_sha)
    }

    /// Use the same identity and GitHub ref authority for dispatch and recovery as for registration.
    pub async fn verified_task(
        &self,
        id: &str,
    ) -> Result<(Task, Project, Ready, String), TaskError> {
        let ready = self.deps.require().await?;
        let task = self.task(id).await?;
        let project = self.project(&task.project).await?;
        let sha = self
            .verify(&ready, &project, task.brief.delivery.as_deref())
            .await?;
        Ok((task, project, ready, sha))
    }

    /// Registrations and relocations share one CAS guard. Only project rows own the path,
    /// so moving a checkout cannot leave an old copy of that association behind.
    async fn register(
        &self,
        request: &str,
        mut preview: Project,
        rebind: Option<(&str, u64)>,
        now: u64,
    ) -> Result<Decision, TaskError> {
        let guard = self
            .load::<Registry>(REGISTRY, ALL)
            .await?
            .map(|r| r.revision);
        let (known, unknown) = self.projects().await?;
        if !unknown.is_empty() {
            return Err(TaskError::NeedsNewerBoki);
        }
        let occupant = known.iter().find(|p| p.common_dir == preview.common_dir);
        let before = if let Some((id, revision)) = rebind {
            let old = known
                .iter()
                .find(|p| p.id == id)
                .ok_or(TaskError::NoProject)?;
            if old.revision != revision {
                return Err(TaskError::Stale);
            }
            let after = preview.binding.as_ref().ok_or(TaskError::BindingChanged)?;
            if occupant.is_some_and(|project| project.id != old.id)
                || old
                    .binding
                    .as_ref()
                    .is_some_and(|b| b.host != after.host || b.repository_id != after.repository_id)
            {
                return Err(TaskError::BindingChanged);
            }
            preview.id = old.id.clone();
            preview.created_at = old.created_at;
            Some(revision)
        } else if let Some(existing) = occupant {
            if !same_binding(existing, &preview) || existing.target != preview.target {
                return Err(TaskError::BindingChanged);
            }
            return Ok(Decision::there_already(
                existing.id.clone(),
                existing.revision,
            ));
        } else {
            preview.id = format!("project-{}", &sha256_hex(request.as_bytes())[..32]);
            preview.created_at = now;
            None
        };
        let places = vec![place(ALL, "", preview.created_at)];
        Ok(Decision {
            rows: vec![
                row(PROJECTS, &preview.id, before, &preview, places)?,
                row(REGISTRY, ALL, guard, &Registry {}, vec![])?,
            ],
            checks: vec![],
            done: TaskDone {
                id: preview.id,
                revision: before.unwrap_or(0) + 1,
                created: before.is_none(),
            },
        })
    }

    /// Behind every task of the project. The clock is not enough: it can go back, and a task that
    /// was moved to the end is ahead of it. Creates at the same time come one after the other.
    async fn end_of(&self, project: &str, now: u64) -> Result<u64, TaskError> {
        let (tasks, _) = self.tasks(PROJECT, project).await?;
        let tail = tasks
            .last()
            .map_or(0, |last| last.order.saturating_add(GAP));
        let floor = tail.max(now.saturating_mul(GAP));
        let next = move |last: u64| floor.max(last + 1);
        Ok(next(self.last.update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            next,
        )))
    }

    async fn create(&self, mut task: Task, now: u64) -> Result<Decision, TaskError> {
        if let Some(parent) = &task.parent {
            self.task_in(parent, &task.project).await?;
        }
        let mut rows = vec![];
        if let Some(source) = &task.source {
            let key = source_key(&task.project, source)?;
            let made = self.load::<Made>(SOURCES, &key).await?;
            if let Some(made) = &made {
                let known = self.task(&made.value.task).await?;
                // A cancelled one stays cancelled, so nothing can take the source back from it.
                if known.state != TaskState::Cancelled {
                    return Ok(Decision::there_already(known.id, known.revision));
                }
            }
            let before = made.map(|made| made.revision);
            let made = Made {
                task: task.id.clone(),
            };
            rows.push(row(SOURCES, &key, before, &made, vec![])?);
        }
        task.order = self.end_of(&task.project, now).await?;
        rows.push(task_row(&task, None)?);
        Ok(Decision {
            done: TaskDone {
                id: task.id,
                revision: 1,
                created: true,
            },
            checks: vec![],
            rows,
        })
    }

    async fn change(
        &self,
        id: &str,
        revision: u64,
        change: TaskChange,
        now: u64,
    ) -> Result<Decision, TaskError> {
        let mut task = self.task(id).await?;
        if task.revision != revision {
            return Err(TaskError::Stale);
        }
        if task.state == TaskState::Cancelled {
            return Err(TaskError::Refused("This task was cancelled."));
        }
        let (mut checks, mut rows) = (vec![], vec![]);
        match change {
            TaskChange::Edit(brief) => {
                task.brief = brief.checked()?;
                rows.push(self.out_of_queue(id).await?);
            }
            TaskChange::Move { after } => {
                (task.order, checks, rows) = self.make_room(&task, after.as_deref()).await?;
            }
            TaskChange::Pause { reason } => {
                if task.state == TaskState::Paused {
                    return Err(TaskError::Refused("This task is already paused."));
                }
                task.pause_reason = text(&reason)?;
                task.state = TaskState::Paused;
            }
            TaskChange::Resume => {
                if task.state != TaskState::Paused {
                    return Err(TaskError::Refused("This task isn’t paused."));
                }
                task.pause_reason.clear();
                task.state = TaskState::Todo;
            }
            TaskChange::Cancel => {
                task.pause_reason.clear();
                task.state = TaskState::Cancelled;
            }
            TaskChange::Depend { on } => {
                // Fewer make no circle, and one that this Boki can't read must not hold up the rest.
                if !on.is_subset(&task.dependencies) {
                    checks = self.without_circle(&task, &on).await?;
                }
                task.dependencies = on;
            }
        }
        task.updated_at = task.updated_at.max(now);
        rows.push(task_row(&task, Some(revision))?);
        Ok(Decision {
            done: TaskDone {
                id: task.id,
                revision: revision + 1,
                created: false,
            },
            checks,
            rows,
        })
    }

    /// The rows that led to the answer, unless one of them leads back to `task`. Two changes at the
    /// same time could each close half of a circle, so the commit checks these rows again.
    async fn without_circle(
        &self,
        task: &Task,
        on: &BTreeSet<String>,
    ) -> Result<Vec<RowCheck>, TaskError> {
        let mut seen = BTreeSet::new();
        let mut checks = vec![];
        let mut open: Vec<_> = on.iter().cloned().collect();
        while let Some(id) = open.pop() {
            if id == task.id {
                return Err(TaskError::Circle);
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            let found = self.task_in(&id, &task.project).await?;
            checks.push(check(&found));
            open.extend(found.dependencies);
        }
        Ok(checks)
    }

    /// The order of `task` right behind `after`. When no room is left there, those behind it move up
    /// as far as they have to.
    async fn make_room(
        &self,
        task: &Task,
        after: Option<&str>,
    ) -> Result<(u64, Vec<RowCheck>, Vec<RowChange>), TaskError> {
        if after == Some(task.id.as_str()) {
            return Err(TaskError::Refused("Choose another place for this task."));
        }
        let (mut others, _) = self.tasks(PROJECT, &task.project).await?;
        others.retain(|other| other.id != task.id);
        let behind = match after {
            Some(after) => {
                let after = self.task_in(after, &task.project).await?.id;
                let at = others.iter().position(|other| other.id == after);
                // It was written after the others were read.
                at.ok_or(StoreError::Conflict)? + 1
            }
            None => 0,
        };
        let next = others.split_off(behind);
        let order = match (others.last(), next.first()) {
            (Some(before), Some(next)) => {
                before.order + (next.order.saturating_sub(before.order) / 2).max(1)
            }
            (Some(before), None) => before.order.saturating_add(GAP),
            (None, Some(next)) => next.order.saturating_sub(GAP),
            (None, None) => task.order,
        };
        let mut checks: Vec<_> = others.last().map(check).into_iter().collect();
        let mut rows = vec![];
        let mut taken = order;
        for mut next in next {
            if next.order > taken {
                if rows.is_empty() {
                    checks.push(check(&next));
                }
                break;
            }
            taken += 1;
            next.order = taken;
            rows.push(task_row(&next, Some(next.revision))?);
        }
        Ok((order, checks, rows))
    }

    pub(crate) async fn task(&self, id: &str) -> Result<Task, TaskError> {
        let row = self.load(TASKS, id).await?;
        row.map(task).ok_or(TaskError::NoTask)
    }

    async fn task_in(&self, id: &str, project: &str) -> Result<Task, TaskError> {
        let task = self.task(id).await?;
        if task.project != project {
            return Err(TaskError::OtherProject);
        }
        Ok(task)
    }

    /// In order, and the ids of those that need a newer Boki.
    pub(super) async fn tasks(
        &self,
        index: &str,
        group: &str,
    ) -> Result<(Vec<Task>, Vec<String>), TaskError> {
        let (rows, newer) = self.list(TASKS, index, group).await?;
        let mut tasks: Vec<_> = rows.into_iter().map(task).collect();
        tasks.sort_by_cached_key(cursor);
        Ok((tasks, newer))
    }

    async fn list<T: DeserializeOwned>(
        &self,
        area: &str,
        index: &str,
        group: &str,
    ) -> Result<(Vec<Versioned<T>>, Vec<String>), TaskError> {
        let (mut rows, mut newer) = (vec![], vec![]);
        for key in keys(&*self.store, &self.tenant, area, index, group).await? {
            match self.load(area, &key).await {
                Ok(row) => rows.extend(row),
                Err(TaskError::NeedsNewerBoki) => newer.push(key),
                Err(error) => return Err(error),
            }
        }
        Ok((rows, newer))
    }

    pub(super) async fn load<T: DeserializeOwned>(
        &self,
        area: &str,
        key: &str,
    ) -> Result<Option<Versioned<T>>, TaskError> {
        let Some(row) = self.store.load_row(&self.tenant, area, key).await? else {
            return Ok(None);
        };
        let Format { format } = serde_json::from_str(&row.value).map_err(broken)?;
        if format > format_for(area) {
            return Err(TaskError::NeedsNewerBoki);
        }
        Ok(Some(Versioned {
            revision: row.revision,
            value: serde_json::from_str(&row.value).map_err(broken)?,
        }))
    }
}

impl Decision {
    fn there_already(id: String, revision: u64) -> Self {
        Self {
            done: TaskDone {
                id,
                revision,
                created: false,
            },
            checks: vec![],
            rows: vec![],
        }
    }
}

/// The main folder and the common Git directory.
fn repository(folder: &str) -> Result<(String, String), TaskError> {
    let folder = fs::canonicalize(folder).map_err(|_| TaskError::NoRepository)?;
    let found = git::repository(&folder).ok_or(TaskError::NoRepository)?;
    let common = found.git_dir().ok_or(TaskError::NoRepository)?;
    let root = found.main_folder().ok_or(TaskError::NoMainFolder)?;
    let word = |path: &Path| path.to_str().map(ToOwned::to_owned);
    word(&root).zip(word(&common)).ok_or(TaskError::Refused(
        "Boki can’t use a folder with this name.",
    ))
}

#[derive(Serialize, Deserialize)]
struct Registry {}

fn format_for(area: &str) -> u32 {
    match area {
        PROJECTS => PROJECT_FORMAT,
        TASKS => TASK_FORMAT,
        RULES => RULES_FORMAT,
        ALLOWANCE => ALLOWANCE_FORMAT,
        _ => FORMAT,
    }
}

fn same_binding(a: &Project, b: &Project) -> bool {
    a.core_id.is_some()
        && a.core_id == b.core_id
        && a.root == b.root
        && a.common_dir == b.common_dir
        && a.binding
            .as_ref()
            .zip(b.binding.as_ref())
            .is_some_and(|(a, b)| {
                a.host == b.host
                    && a.repository_id == b.repository_id
                    && a.account_id == b.account_id
                    && a.remote == b.remote
                    && a.full_name.eq_ignore_ascii_case(&b.full_name)
            })
}

fn project(row: Versioned<Project>) -> Project {
    Project {
        revision: row.revision,
        ..row.value
    }
}

fn task(row: Versioned<Task>) -> Task {
    Task {
        revision: row.revision,
        ..row.value
    }
}

fn cursor(task: &Task) -> TaskCursor {
    TaskCursor {
        order: task.order,
        id: task.id.clone(),
    }
}

pub(super) fn check(task: &Task) -> RowCheck {
    RowCheck {
        area: TASKS.into(),
        key: task.id.clone(),
        revision: task.revision,
    }
}

/// The indexes hold what never changes, so that whoever reads all pages of one misses no task that
/// moves meanwhile.
fn task_row(task: &Task, expected: Option<u64>) -> Result<RowChange, StoreError> {
    let places = vec![
        place(ALL, "", task.created_at),
        place(PROJECT, &task.project, task.created_at),
    ];
    row(TASKS, &task.id, expected, task, places)
}

pub(super) fn row<T: Serialize>(
    area: &str,
    key: &str,
    expected: Option<u64>,
    value: &T,
    places: Vec<Place>,
) -> Result<RowChange, StoreError> {
    let format = format_for(area);
    json_change(area, key.into(), expected, &Row { format, value }, places)
}

fn place(index: &str, group: &str, at: u64) -> Place {
    Place {
        index: index.into(),
        group: group.into(),
        at,
    }
}

/// Kept for good, so it is spelled out and does not follow the shape of [`Source`].
fn source_key(project: &str, source: &Source) -> Result<String, StoreError> {
    match source {
        Source::Message { thread, message } => digest(&("message", project, thread, message)),
        Source::GitHub(object) => digest(&(
            "github",
            project,
            &object.host,
            object.repository_id,
            &object.node_id,
        )),
    }
}

fn digest<T: Serialize>(value: &T) -> Result<String, StoreError> {
    Ok(sha256_hex(&serde_json::to_vec(value).map_err(broken)?))
}

fn broken(error: serde_json::Error) -> StoreError {
    StoreError::Backend(error.into())
}

#[cfg(all(test, not(target_os = "macos")))]
#[tokio::test]
async fn no_code_commands_without_a_supported_core() {
    use crate::tasks::{DependencyError, TaskError, TaskQuery, TaskStore};
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    let store = byok_store::SqliteStore::open(&dir.path().join("tasks.sqlite")).unwrap();
    let tasks = TaskStore::new(Arc::new(store), byok_kernel::TenantId::new("test").unwrap());
    assert!(matches!(
        tasks.view(TaskQuery::default()).await,
        Err(TaskError::Dependency(DependencyError::CoreMissing))
    ));
}
