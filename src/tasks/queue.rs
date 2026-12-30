//! Which tasks Boki may start by itself, and how many. The user says both: so many starts for a
//! project, with one service, and each task on its own. Beside that
//! they can let Boki use the same starts to put right what fails its checks. All of it is only for a
//! command of the user, see [`TaskAction`].

use byok_store::runs::{RowChange, RowCheck};
use serde::{Deserialize, Serialize};

use super::storage::{Decision, check, row};
use super::{
    Project, ReviewProfile, Starts, Switch, Task, TaskAction, TaskDone, TaskError, TaskState,
    TaskStore,
};

pub(super) const ALLOWANCE: &str = "boki.project_starts";
const QUEUED: &str = "boki.task_queued";

/// The most that the user can allow at once.
pub const STARTS_MAX: u32 = 20;

/// What Boki may still start by itself in a project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allowance {
    /// 0: nothing. Each start takes one, for good.
    pub left: u32,
    /// The only one that Boki may start an agent with.
    pub service: Option<ReviewProfile>,
    /// Boki may also use them to put right what fails its checks, in any task of the project.
    pub fixes: bool,
    /// What a change that allows more has to name. 0: nobody has said anything yet.
    pub revision: u64,
}

#[derive(Serialize, Deserialize)]
struct Allowed {
    left: u32,
    service: Option<ReviewProfile>,
    /// Nobody was asked this in format 1.
    #[serde(default)]
    fixes: bool,
    /// As in [`super::automatic`]: for another folder or repository the user has said nothing.
    project: u64,
}

/// It is only good for what the user saw. A start, or another folder or repository of the project,
/// ends it without a write. An edit of the task writes it, so that the old words don't bring it back.
#[derive(Default, Serialize, Deserialize)]
struct Queued {
    on: bool,
    /// The [`Project::revision`].
    project: u64,
    /// The [`Report::generation`](crate::managed::Report) of the last run. 0: there was none.
    run: u64,
}

impl TaskStore {
    /// One that only a newer Boki can read allows nothing.
    pub async fn allowance(&self, project: &Project) -> Result<Allowance, TaskError> {
        let row = match self.load::<Allowed>(ALLOWANCE, &project.id).await {
            Err(TaskError::NeedsNewerBoki) => return Ok(Allowance::default()),
            row => row?,
        };
        let Some(row) = row else {
            return Ok(Allowance::default());
        };
        let is_for_this = row.value.project == project.revision;
        Ok(Allowance {
            left: if is_for_this { row.value.left } else { 0 },
            service: row.value.service.filter(|_| is_for_this),
            fixes: row.value.fixes && is_for_this,
            revision: row.revision,
        })
    }

    /// Whether the user has queued this task as it is now. `run` is the generation of its last run.
    #[cfg(target_os = "macos")]
    pub(crate) async fn queued(
        &self,
        project: &Project,
        task: &Task,
        run: u64,
    ) -> Result<Switch, TaskError> {
        let row = match self.load::<Queued>(QUEUED, &task.id).await {
            Err(TaskError::NeedsNewerBoki) => return Ok(Switch::default()),
            row => row?,
        };
        Ok(row.map_or_else(Switch::default, |row| Switch {
            on: row.value.on && row.value.run == run && row.value.project == project.revision,
            revision: row.revision,
        }))
    }

    #[cfg(target_os = "macos")]
    pub(crate) async fn starting_projects(
        &self,
    ) -> Result<std::collections::BTreeSet<String>, TaskError> {
        let mut all = std::collections::BTreeSet::new();
        for project in self.projects().await?.0 {
            if self.allowance(&project).await?.left > 0 {
                all.insert(project.id);
            }
        }
        Ok(all)
    }

    /// The pause, when it is off and something is on that it would hold back.
    #[cfg(target_os = "macos")]
    pub(crate) async fn may_begin(&self) -> Result<Option<Switch>, TaskError> {
        let pause = self.paused().await?;
        let is_on = !pause.on
            && !(self.automatic_projects().await?.is_empty()
                && self.starting_projects().await?.is_empty());
        Ok(is_on.then_some(pause))
    }

    /// For the commit of a start: it takes one from what is allowed, and fails when the user has
    /// changed that.
    #[cfg(target_os = "macos")]
    pub(crate) fn take_start(
        project: &Project,
        allowed: &Allowance,
    ) -> Result<RowChange, TaskError> {
        let after = Allowed {
            left: allowed.left.checked_sub(1).ok_or(TaskError::Stale)?,
            service: allowed.service.clone(),
            fixes: allowed.fixes,
            project: project.revision,
        };
        let before = Some(allowed.revision);
        Ok(row(ALLOWANCE, &project.id, before, &after, vec![])?)
    }

    /// For the commit of a start: it fails when the user has taken the task out of the queue.
    #[cfg(target_os = "macos")]
    pub(crate) fn still_queued(task: &Task, queued: Switch) -> RowCheck {
        RowCheck {
            area: QUEUED.into(),
            key: task.id.clone(),
            revision: queued.revision,
        }
    }

    pub(super) async fn allow_starts(
        &self,
        project: &str,
        revision: u64,
        allow: Option<&Starts>,
    ) -> Result<Decision, TaskError> {
        let owner = self.project(project).await?;
        let known = self.load::<Allowed>(ALLOWANCE, project).await?;
        let after = match allow {
            None => Allowed {
                left: 0,
                service: None,
                fixes: false,
                project: owner.revision,
            },
            Some(allow) => {
                if !(1..=STARTS_MAX).contains(&allow.count) {
                    return Err(TaskError::Refused("Choose how many tasks Boki may start."));
                }
                if !allow.service.is_well_formed() {
                    return Err(TaskError::Refused(
                        "Choose the service for the tasks that Boki starts.",
                    ));
                }
                if allow.project != owner.revision {
                    return Err(TaskError::Stale);
                }
                Allowed {
                    left: allow.count,
                    service: Some(allow.service.clone()),
                    fixes: allow.fixes,
                    project: owner.revision,
                }
            }
        };
        let now = known.map(|row| row.revision);
        // Taking it back is right whatever has changed since the user looked.
        if allow.is_some() && now.unwrap_or(0) != revision {
            return Err(TaskError::Stale);
        }
        let change = row(ALLOWANCE, project, now, &after, vec![]);
        Ok(said(project, now, change?, vec![]))
    }

    /// For the commit of an edit. It is written also when the user has never queued the task: only so
    /// does one of the two fail when they come at the same time.
    pub(super) async fn out_of_queue(&self, task: &str) -> Result<RowChange, TaskError> {
        let now = self.load::<Queued>(QUEUED, task).await?;
        let now = now.map(|row| row.revision);
        Ok(row(QUEUED, task, now, &Queued::default(), vec![])?)
    }

    pub(super) async fn queue(
        &self,
        id: &str,
        revision: u64,
        seen: Option<super::Shown>,
    ) -> Result<Decision, TaskError> {
        let task = self.task(id).await?;
        let now = self.load::<Queued>(QUEUED, id).await?;
        let now = now.map(|row| row.revision);
        let mut checks = vec![];
        let after = match seen {
            None => Queued::default(),
            Some(seen) => {
                let project = self.project(&task.project).await?;
                if now.unwrap_or(0) != revision
                    || (task.revision, project.revision) != (seen.task, seen.project)
                {
                    return Err(TaskError::Stale);
                }
                if task.state != TaskState::Todo {
                    return Err(TaskError::Refused("This can’t be done with this task now."));
                }
                checks.push(check(&task));
                Queued {
                    on: true,
                    project: seen.project,
                    run: seen.run,
                }
            }
        };
        Ok(said(id, now, row(QUEUED, id, now, &after, vec![])?, checks))
    }
}

fn said(id: &str, before: Option<u64>, change: RowChange, checks: Vec<RowCheck>) -> Decision {
    Decision {
        done: TaskDone {
            id: id.to_owned(),
            revision: before.unwrap_or(0) + 1,
            created: before.is_none(),
        },
        checks,
        rows: vec![change],
    }
}

impl TaskAction {
    /// Only for the user to decide, beside what else happens to the task.
    pub(crate) fn is_switch(&self) -> bool {
        matches!(
            self,
            Self::Automatic { .. }
                | Self::PauseAll { .. }
                | Self::AllowStarts { .. }
                | Self::Queue { .. }
                | Self::TellChief { .. }
        )
    }
}
