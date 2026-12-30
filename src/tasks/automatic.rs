//! What the user lets Boki do by itself: a switch for each project, and one that holds all of it
//! back. Both are only for a command of the user, see [`TaskAction`].

use byok_store::Versioned;
#[cfg(target_os = "macos")]
use byok_store::runs::RowChange;
use byok_store::runs::RowCheck;
use serde::{Deserialize, Serialize};

use super::rules::{PROJECTS, RULES};
use super::storage::{ALL, Decision, PROJECT, row};
use super::{Project, StoredRules, TaskAction, TaskDone, TaskError, TaskStore};

const AUTOMATIC: &str = "boki.project_advance";
const PAUSE: &str = "boki.advance_pause";
const CHIEF: &str = "boki.project_chief";

const OTHER_RULES: &str = "The rules or the folder of this project have changed since you opened them. Open them again first.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Switch {
    pub on: bool,
    /// What a change that lets Boki go on has to name. 0: nobody has touched it yet.
    pub revision: u64,
}

/// How far Boki may go. Whoever allowed the checks has not allowed anything that costs model use, so
/// that needs a level of its own.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Level {
    Off,
    /// Of the versions of tasks that the user has started.
    Checks,
}

#[derive(Serialize, Deserialize)]
struct Automatic {
    level: Level,
    /// The [`Project::revision`] that it was said for. The folder or the repository of another one
    /// can be different, so for that one the user has said nothing.
    project: u64,
}

/// Whether the Chief may hear how much waits in this project.
#[derive(Serialize, Deserialize)]
struct ForChief {
    on: bool,
    /// As in [`Automatic`].
    project: u64,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Pause {
    on: bool,
}

impl TaskAction {
    /// What only holds Boki back must not wait for `hc` or GitHub. Going on is looked at again
    /// before each step.
    pub(super) fn needs_access(&self) -> bool {
        !matches!(
            self,
            Self::Automatic { on: None, .. }
                | Self::PauseAll { .. }
                | Self::AllowStarts { allow: None, .. }
                | Self::Queue { on: None, .. }
                | Self::TellChief { on: None, .. }
        )
    }

    fn needs_consent(&self) -> bool {
        matches!(
            self,
            Self::Automatic { on: Some(_), .. }
                | Self::PauseAll { on: false, .. }
                | Self::TellChief { on: Some(_), .. }
        )
    }
}

#[cfg(target_os = "macos")]
fn check(area: &str, key: &str, switch: Switch) -> RowCheck {
    RowCheck {
        area: area.into(),
        key: key.into(),
        revision: switch.revision,
    }
}

fn known<T>(row: Option<&Versioned<T>>) -> u64 {
    row.map_or(0, |row| row.revision)
}

impl TaskStore {
    /// One that only a newer Boki can read is off.
    pub async fn automatic(&self, project: &Project) -> Result<Switch, TaskError> {
        let row = match self.load::<Automatic>(AUTOMATIC, &project.id).await {
            Err(TaskError::NeedsNewerBoki) => return Ok(Switch::default()),
            row => row?,
        };
        let on = |it: &Versioned<Automatic>| {
            it.value.level == Level::Checks && it.value.project == project.revision
        };
        Ok(Switch {
            on: row.as_ref().is_some_and(on),
            revision: known(row.as_ref()),
        })
    }

    /// Whether the Chief may hear how much waits in this project. One that only a newer Boki can read
    /// is off.
    pub async fn tells_chief(&self, project: &Project) -> Result<Switch, TaskError> {
        let row = match self.load::<ForChief>(CHIEF, &project.id).await {
            Err(TaskError::NeedsNewerBoki) => return Ok(Switch::default()),
            row => row?,
        };
        Ok(Switch {
            on: row
                .as_ref()
                .is_some_and(|it| it.value.on && it.value.project == project.revision),
            revision: known(row.as_ref()),
        })
    }

    /// The tasks that the Chief may hear about, the ids of those that only a newer Boki can read, and
    /// what is different once the user has taken that back or moved one of the projects.
    #[cfg(target_os = "macos")]
    pub(crate) async fn for_chief(
        &self,
    ) -> Result<(Vec<super::Task>, Vec<String>, Vec<RowCheck>), TaskError> {
        let (mut tasks, mut newer, mut said) = (vec![], vec![], vec![]);
        for project in self.projects().await?.0 {
            let switch = self.tells_chief(&project).await?;
            if !switch.on {
                continue;
            }
            let (readable, others) = self.tasks(PROJECT, &project.id).await?;
            tasks.extend(readable);
            newer.extend(others);
            said.push(check(CHIEF, &project.id, switch));
            said.push(RowCheck {
                area: PROJECTS.into(),
                revision: project.revision,
                key: project.id,
            });
        }
        Ok((tasks, newer, said))
    }

    /// Every task that this Boki can read of the projects that `ready` is for, with the folder.
    #[cfg(target_os = "macos")]
    pub(crate) async fn of_account(
        &self,
        ready: &super::Ready,
    ) -> Result<Vec<(super::Task, String)>, TaskError> {
        let mut all = vec![];
        for project in self.projects().await?.0 {
            let account = project.binding.as_ref().map(|it| it.account_id);
            if project.core_id.as_ref() == Some(&ready.core_id) && account == Some(ready.account_id)
            {
                let tasks = self.tasks(PROJECT, &project.id).await?.0;
                all.extend(tasks.into_iter().map(|it| (it, project.root.clone())));
            }
        }
        Ok(all)
    }

    #[cfg(target_os = "macos")]
    pub(crate) async fn automatic_projects(
        &self,
    ) -> Result<std::collections::BTreeSet<String>, TaskError> {
        let mut on = std::collections::BTreeSet::new();
        for project in self.projects().await?.0 {
            if self.automatic(&project).await?.on {
                on.insert(project.id);
            }
        }
        Ok(on)
    }

    /// Those that this Boki can read.
    #[cfg(target_os = "macos")]
    pub(crate) async fn of_projects(
        &self,
        projects: &std::collections::BTreeSet<String>,
    ) -> Result<Vec<super::Task>, TaskError> {
        let mut all = vec![];
        for project in projects {
            all.extend(self.tasks(PROJECT, project).await?.0);
        }
        Ok(all)
    }

    /// Whether everything is held back. One that only a newer Boki can read does.
    pub async fn paused(&self) -> Result<Switch, TaskError> {
        match self.load::<Pause>(PAUSE, ALL).await {
            Err(TaskError::NeedsNewerBoki) => Ok(Switch {
                on: true,
                revision: 0,
            }),
            row => {
                let row = row?;
                Ok(Switch {
                    on: row.as_ref().is_some_and(|it| it.value.on),
                    revision: known(row.as_ref()),
                })
            }
        }
    }

    /// For the commit of what Boki does by itself: it fails when one of them has changed since. A
    /// row that is not there can't be checked, so it is made.
    #[cfg(target_os = "macos")]
    pub(crate) fn unless_held(
        project: &Project,
        automatic: Switch,
        pause: Switch,
    ) -> Result<(Vec<RowCheck>, Vec<RowChange>), TaskError> {
        let (mut checks, rows) = Self::unless_paused(pause)?;
        checks.push(check(AUTOMATIC, &project.id, automatic));
        Ok((checks, rows))
    }

    /// The part of it that is for all projects.
    #[cfg(target_os = "macos")]
    pub(crate) fn unless_paused(
        pause: Switch,
    ) -> Result<(Vec<RowCheck>, Vec<RowChange>), TaskError> {
        if pause.revision > 0 {
            return Ok((vec![check(PAUSE, ALL, pause)], vec![]));
        }
        let made = row(PAUSE, ALL, None, &Pause { on: false }, vec![])?;
        Ok((vec![], vec![made]))
    }

    pub(super) async fn switch(&self, action: &TaskAction) -> Result<Decision, TaskError> {
        let mut checks = vec![];
        let (id, revision, now, change) = match action {
            TaskAction::AllowStarts {
                project,
                revision,
                allow,
            } => return self.allow_starts(project, *revision, allow.as_ref()).await,
            TaskAction::Queue { task, revision, on } => {
                return self.queue(task, *revision, *on).await;
            }
            TaskAction::Automatic {
                project,
                revision,
                on,
            } => {
                let owner = self.project(project).await?;
                let now = known(self.load::<Automatic>(AUTOMATIC, project).await?.as_ref());
                let level = match on {
                    None => Level::Off,
                    Some(shown) => {
                        let rules = match self.rules(project).await? {
                            StoredRules::None => 0,
                            StoredRules::Rules(rules) => rules.revision,
                            // The page can't show what the user would agree to.
                            StoredRules::Newer => return Err(TaskError::NeedsNewerBoki),
                        };
                        if (shown.project, shown.rules) != (owner.revision, rules) {
                            return Err(TaskError::Refused(OTHER_RULES));
                        }
                        checks.extend((rules > 0).then(|| RowCheck {
                            area: RULES.into(),
                            key: project.clone(),
                            revision: rules,
                        }));
                        Level::Checks
                    }
                };
                let after = Automatic {
                    level,
                    project: owner.revision,
                };
                let before = (now > 0).then_some(now);
                let change = row(AUTOMATIC, project, before, &after, vec![])?;
                (project.as_str(), *revision, now, change)
            }
            TaskAction::TellChief {
                project,
                revision,
                on,
            } => {
                let owner = self.project(project).await?;
                if on.is_some_and(|shown| shown != owner.revision) {
                    return Err(TaskError::Refused(OTHER_RULES));
                }
                let now = known(self.load::<ForChief>(CHIEF, project).await?.as_ref());
                let after = ForChief {
                    on: on.is_some(),
                    project: owner.revision,
                };
                let before = (now > 0).then_some(now);
                let change = row(CHIEF, project, before, &after, vec![])?;
                (project.as_str(), *revision, now, change)
            }
            TaskAction::PauseAll { revision, on } => {
                let now = known(self.load::<Pause>(PAUSE, ALL).await?.as_ref());
                let before = (now > 0).then_some(now);
                let change = row(PAUSE, ALL, before, &Pause { on: *on }, vec![])?;
                (ALL, *revision, now, change)
            }
            _ => return Err(TaskError::Stale),
        };
        // Holding back is right whatever has changed since the user looked.
        if now != revision && action.needs_consent() {
            return Err(TaskError::Stale);
        }
        Ok(Decision {
            done: TaskDone {
                id: id.to_owned(),
                revision: now + 1,
                created: now == 0,
            },
            checks,
            rows: vec![change],
        })
    }
}
