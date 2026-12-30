//! Local Code tasks bound to a GitHub repository and a checkout. See ADR-0006 and ADR-0007.

mod automatic;
mod deps;
mod evidence;
mod queue;
mod rules;
mod storage;
mod verdict;

use std::collections::BTreeSet;

use byok_store::StoreError;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

pub use automatic::Switch;
pub(crate) use deps::pull::{BranchSeen, Wanted};
pub use deps::pull::{Gap, Method, PullSeen, PullStatus};
pub use deps::{CodeAccess, CoreSocket, Dependencies, DependencyError, Ready, Settle};
pub use evidence::{
    Acceptance, Agent, By, Candidate, Carried, Entry, Evidence, EvidenceStore, Fact, FailedCheck,
    Filed, Finding, HostStep, Kept, Opinion, Origin, Outcome, Rebase, Record, Repository, Round,
    Seat, Seen, Sender, Submission, UserStep,
};
pub(crate) use evidence::{RECORD_FULL, SAME_AGAIN};
pub use queue::{Allowance, STARTS_MAX};
pub use rules::{Basis, Check, ReviewProfile, Rules, StoredRules};
pub use storage::TaskStore;
pub(crate) use verdict::carries;
pub use verdict::{
    Accepted, CheckGap, CheckRule, Delivered, Facts, Fix, Judged, Lapse, Missing, Policy,
    ROUNDS_MAX, Relation, Reviews, Stage, Step, Verdict, Worth, decide,
};

/// The most tasks of one [`TaskView`].
pub const PAGE_MAX: usize = 200;

const NAME_MAX: usize = 200;
const TEXT_MAX: usize = 8_000;
const CRITERIA_MAX: usize = 50;
const ID_MAX: usize = 256;

/// A binding verified by GitHub. The target SHA is a receipt, never proof of a current ref.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubBinding {
    pub host: String,
    pub account_id: u64,
    pub repository_id: u64,
    pub full_name: String,
    pub remote: String,
    pub base_sha: String,
}

/// A local Git repository that the user registered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    /// The main folder, also when a linked worktree or a folder inside was registered.
    pub root: String,
    /// The Git directory that all worktrees share. It identifies the local copy, not its owner.
    pub common_dir: String,
    /// Older projects require a local confirmation before a core can operate on them.
    #[serde(default)]
    pub core_id: Option<String>,
    /// Version 1 projects require explicit confirmation before use.
    #[serde(default)]
    pub binding: Option<GitHubBinding>,
    /// The ref that results usually go into.
    pub target: Option<String>,
    pub created_at: u64,
    #[serde(skip)]
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub project: String,
    pub brief: Brief,
    /// Where it came from, when it did not begin here.
    pub source: Option<Source>,
    /// The task that this one is a part of. It never changes.
    pub parent: Option<String>,
    /// What comes first. All in the same project, and never in a circle.
    pub dependencies: BTreeSet<String>,
    /// The place among the tasks, smallest first; equal ones are in the order of their ids.
    pub order: u64,
    pub state: TaskState,
    /// Why it is paused; empty in another state, and when the user gave no reason.
    pub pause_reason: String,
    pub created_at: u64,
    pub updated_at: u64,
    /// What a change of this task has to name.
    #[serde(skip)]
    pub revision: u64,
}

/// What the user writes about a task.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Brief {
    pub title: String,
    pub goal: String,
    /// What must hold before the user accepts it.
    pub criteria: Vec<String>,
    /// The ref that the result goes into. None: it goes nowhere.
    pub delivery: Option<String>,
}

/// One source has at most one task in a project that is not cancelled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source<G = GitHubObject> {
    /// A message of a chat in Boki.
    Message { thread: String, message: String },
    #[serde(rename = "github")]
    GitHub(G),
}

/// The owner picks a number in the chosen project. Only the Host can supply its identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GitHubNumber {
    pub number: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubObject {
    pub host: String,
    pub repository_id: u64,
    pub node_id: String,
    pub number: i32,
    pub object_type: GitHubType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitHubType {
    Issue,
    PullRequest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Todo,
    Paused,
    /// For good.
    Cancelled,
}

/// What the user at this computer wants. It has no `Deserialize`, so that no message, tool or
/// phone can be read as one.
#[derive(Clone, Debug)]
pub struct TaskCommand {
    /// Made by the caller for one intent. Sending it again does nothing more and returns the same.
    pub request: String,
    pub action: TaskAction,
}

#[derive(Clone, Debug, Serialize)]
pub enum TaskAction {
    /// Uses GitHub's default branch when no target is supplied. Reusing a registration requires
    /// the same checkout, binding and resolved target.
    Register {
        folder: String,
        target: Option<String>,
    },
    /// Confirm exactly the repository and branch that the owner previewed.
    Confirm { project: Project },
    /// Explicitly bind an old project or confirm a new location for the same repository.
    Rebind {
        project: String,
        revision: u64,
        confirmed: Project,
    },
    /// At the end of its project. A source whose task is not cancelled makes no other.
    Create {
        project: String,
        brief: Brief,
        source: Option<Source<GitHubNumber>>,
        parent: Option<String>,
    },
    Change {
        task: String,
        /// The [`Task::revision`] that the user saw.
        revision: u64,
        change: TaskChange,
    },
    /// What the project asks of a change from now on, all of it.
    Rules {
        project: String,
        /// The [`Rules::revision`] that the user saw.
        revision: u64,
        rules: Rules,
    },
    /// Whether Boki runs the checks of this project by itself, for tasks that the user has started.
    /// It ends when the project gets another folder or repository.
    Automatic {
        project: String,
        /// The [`Switch::revision`] that the user saw. Switching it off needs no certain one.
        revision: u64,
        /// None: switch it off.
        on: Option<Consent>,
    },
    /// Whether the Chief hears how much waits for the user in this project, as numbers. It ends when
    /// the project gets another folder or repository.
    TellChief {
        project: String,
        /// The [`Switch::revision`] that the user saw. Switching it off needs no certain one.
        revision: u64,
        /// The [`Project::revision`] that the page showed. None: switch it off.
        on: Option<u64>,
    },
    /// Boki begins nothing by itself, in no project. What runs goes on. The revision is as in
    /// [`Self::Automatic`], and only going on again needs a certain one.
    PauseAll { revision: u64, on: bool },
    /// How many of the queued tasks of this project Boki may start by itself from now on. It ends
    /// when the project gets another folder or repository.
    AllowStarts {
        project: String,
        /// The [`Allowance::revision`] that the user saw. Taking it back needs no certain one.
        revision: u64,
        /// None: no more.
        allow: Option<Starts>,
    },
    /// Boki may start this task once, when its turn comes. It ends with the next run, whoever starts
    /// that, with an edit, and when the project gets another folder or repository.
    Queue {
        task: String,
        /// The [`Switch::revision`] that the user saw. Taking it out needs no certain one.
        revision: u64,
        /// None: take it out.
        on: Option<Shown>,
    },
}

/// Each start uses the service, so the user names both.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Starts {
    /// Up to [`STARTS_MAX`].
    pub count: u32,
    pub service: ReviewProfile,
    /// Also for a version that fails its checks, in any task of the project, see
    /// [`FIXES_MAX`](crate::managed::advance::FIXES_MAX).
    pub fixes: bool,
    /// The [`Project::revision`].
    pub project: u64,
}

/// The task as the page showed it when the user queued it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Shown {
    /// The [`Task::revision`].
    pub task: u64,
    /// The [`Project::revision`].
    pub project: u64,
    /// The [`Report::generation`](crate::managed::Report) of its last run. 0: it never ran.
    pub run: u64,
}

/// What the page showed when the user let Boki run the checks: they agree to these commands in this
/// folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Consent {
    /// The [`Project::revision`].
    pub project: u64,
    /// The [`Rules::revision`]. 0: there are no rules yet.
    pub rules: u64,
}

#[derive(Clone, Debug, Serialize)]
pub enum TaskChange {
    Edit(Brief),
    /// Right behind another task of the project. None: before all of them.
    Move {
        after: Option<String>,
    },
    Pause {
        reason: String,
    },
    Resume,
    Cancel,
    /// All that comes first from now on.
    Depend {
        on: BTreeSet<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDone {
    /// The project of [`TaskAction::Register`], [`TaskAction::Rules`], [`TaskAction::Automatic`],
    /// [`TaskAction::TellChief`] and [`TaskAction::AllowStarts`], otherwise the task.
    pub id: String,
    pub revision: u64,
    /// False when the project, or a task of this source, was there before, and for a change.
    pub created: bool,
}

/// A task entry for the desktop command palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskSearchItem {
    pub id: String,
    pub title: String,
    pub project: String,
}

#[derive(Clone, Debug, Default)]
pub struct TaskQuery {
    /// Fetch only the current approval owners and their project labels.
    pub approvals_only: bool,
    /// None: all projects.
    pub project: Option<String>,
    pub state: Option<TaskState>,
    /// [`TaskView::next`] of the page before.
    pub after: Option<TaskCursor>,
    /// From 1 to [`PAGE_MAX`].
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TaskCursor {
    order: u64,
    id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalOwner {
    pub identity: u64,
    pub task: Task,
    pub attempt: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskView {
    /// How the last run of a task stands.
    pub phases: std::collections::BTreeMap<String, crate::managed::Phase>,
    /// Of the tasks that have had a version to judge.
    pub stages: std::collections::BTreeMap<String, Stage>,
    pub active: Vec<(String, u64, u64)>,
    /// Whether Boki runs the checks by itself, for each of `projects`.
    pub automatic: std::collections::BTreeMap<String, Switch>,
    /// On: it does so in none of them.
    pub pause: Switch,
    /// Whether the Chief hears how much waits, for each of `projects`.
    pub chief: std::collections::BTreeMap<String, Switch>,
    /// What Boki may start by itself, for each of `projects`.
    pub starts: std::collections::BTreeMap<String, Allowance>,
    /// Those of `tasks` that wait for Boki to start them.
    pub queued: BTreeSet<String>,
    /// The registered task and attempt for each running managed thread, across all projects.
    pub approval_owners: std::collections::BTreeMap<String, ApprovalOwner>,
    /// All of them, the oldest first.
    pub projects: Vec<Project>,
    /// Bound projects whose repository or target could not be verified for this view.
    pub projects_needing_verification: BTreeSet<String>,
    /// One page, in order.
    pub tasks: Vec<Task>,
    pub next: Option<TaskCursor>,
    /// Of all tasks of the query's project, whatever its state and its page.
    pub totals: TaskTotals,
    /// Ids of what only a newer Boki can read. They are in no other field.
    pub newer_projects: Vec<String>,
    pub newer_tasks: Vec<String>,
    /// Ids of the tasks whose last run or record only another version of Boki can read, a newer or an
    /// older one. Such a run has no phase here, and such a record no stage.
    pub other_runs: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TaskTotals {
    pub todo: usize,
    pub paused: usize,
    pub cancelled: usize,
    pub working: usize,
    pub review: usize,
    pub done: usize,
}

/// Where a task is on the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Todo,
    Working,
    /// The user decides what comes next.
    Review,
    Done,
    Paused,
    Cancelled,
}

impl Column {
    /// Once there is a version the stage tells, and the phase is only that of the run.
    pub fn of(
        state: TaskState,
        phase: Option<crate::managed::Phase>,
        stage: Option<Stage>,
    ) -> Self {
        match state {
            TaskState::Paused => return Self::Paused,
            TaskState::Cancelled => return Self::Cancelled,
            TaskState::Todo if phase.is_some_and(crate::managed::Phase::is_open) => {
                return Self::Working;
            }
            TaskState::Todo => {}
        }
        match stage {
            Some(Stage::Verifying | Stage::InReview) => Self::Working,
            Some(Stage::ToAccept | Stage::ToDeliver | Stage::Blocked) => Self::Review,
            Some(Stage::Finished) => Self::Done,
            Some(Stage::Working) | None => Self::Todo,
        }
    }
}

/// Hears what became of a command or a query. It is dropped when the Host has stopped.
pub type Answer<T> = oneshot::Sender<Result<T, TaskError>>;

#[derive(Debug, thiserror::Error)]
pub enum TaskError {
    #[error(transparent)]
    Dependency(#[from] DependencyError),
    #[error("{0}")]
    Execution(String),
    #[error(
        "Check the computer, GitHub account and repository. Choose a folder not bound to another project."
    )]
    BindingChanged,
    #[error(
        "GitHub could not verify the repository and target branch. Check access, the remote URL and the branch name."
    )]
    RepositoryUnavailable,
    #[error("Boki is updating. Try again in a moment.")]
    Updating,
    #[error("This was saved by a newer Boki. Update Boki to change it.")]
    NeedsNewerBoki,
    #[error(
        "Another version of Boki worked on this task last, and this one can’t read all of its record. Go on with that version, or make a new task."
    )]
    OtherBoki,
    #[error("This task has changed since you opened it. Check it, then try again.")]
    Stale,
    #[error("This request was already used for something else.")]
    RequestReused,
    #[error("This folder isn’t in a Git repository.")]
    NoRepository,
    #[error("Boki can’t find the main folder of this repository. Choose that folder instead.")]
    NoMainFolder,
    #[error("This project isn’t in Boki.")]
    NoProject,
    #[error("This task isn’t in Boki.")]
    NoTask,
    #[error("Both tasks have to be in the same project.")]
    OtherProject,
    #[error("These tasks would wait for each other.")]
    Circle,
    /// The user has to choose something else.
    #[error("{0}")]
    Refused(&'static str),
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl Brief {
    fn checked(self) -> Result<Self, TaskError> {
        let title = self.title.trim().to_owned();
        if title.is_empty() {
            return Err(TaskError::Refused("Give the task a title."));
        }
        if title.chars().count() > NAME_MAX {
            return Err(TaskError::Refused("Make the title shorter."));
        }
        let criteria: Vec<_> = self
            .criteria
            .iter()
            .map(|one| one.trim().to_owned())
            .filter(|one| !one.is_empty())
            .collect();
        if criteria.len() > CRITERIA_MAX {
            return Err(TaskError::Refused("Give the task fewer conditions."));
        }
        Ok(Self {
            title,
            goal: text(&self.goal)?,
            criteria: criteria
                .iter()
                .map(|one| text(one))
                .collect::<Result<_, _>>()?,
            delivery: self.delivery.map(git_ref).transpose()?,
        })
    }
}

fn text(text: &str) -> Result<String, TaskError> {
    let text = text.trim();
    if text.chars().count() > TEXT_MAX {
        return Err(TaskError::Refused("Make the text shorter."));
    }
    Ok(text.to_owned())
}

/// Whether a check can be called this, in the rules and in the evidence.
fn names_a_check(name: &str) -> bool {
    !name.trim().is_empty() && name.chars().count() <= NAME_MAX && !name.contains(char::is_control)
}

/// Only its shape. Whether it exists is for whoever uses it.
fn git_ref(name: String) -> Result<String, TaskError> {
    let fits = !name.is_empty()
        && name.chars().count() <= NAME_MAX
        && !name.starts_with('-')
        && !name.contains(|c: char| c.is_whitespace() || c.is_control());
    if fits {
        Ok(name)
    } else {
        Err(TaskError::Refused("Choose another branch."))
    }
}
