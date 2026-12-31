//! Local managed development. Only desktop commands can reach this module.
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::tasks::{Basis, By, Evidence, Missing, Record, Seen, Verdict, Worth};

/// Task id, task revision and execution generation. No project data is needed to stop.
pub type Active = (String, u64, u64);

/// How many agents work on tasks at the same time, whoever has started them. The Device keeps one
/// more place, for the main threads.
pub const AGENTS_MAX: usize = 2;

/// The user has allowed one service, and this is not it.
#[cfg(target_os = "macos")]
pub(crate) const OTHER_SERVICE: &str =
    "The chosen service has changed or is not available. Choose it again.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop(u64),
    Retry(u64),
    /// Makes the version of a run that is [`Phase::Held`], from its working copy as it is now.
    Collect(u64),
    Inspect,
}
/// Only how the run stands. What its result is worth is for [`crate::tasks::decide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Preparing,
    Running,
    Stopping,
    Stopped,
    Failed,
    Uncertain,
    /// It ended well, and Boki makes a version of what it left.
    Collecting,
    /// It ended well, and something keeps Boki from making the version. It tries again
    /// with [`Action::Collect`].
    Held,
    /// Its version is made.
    Ended,
}

impl Phase {
    /// It uses the place of the device for a background task.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Preparing | Self::Running | Self::Stopping | Self::Uncertain
        )
    }

    /// It goes on by itself.
    pub fn is_open(self) -> bool {
        self.is_active() || self == Self::Collecting
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub generation: u64,
    pub phase: Phase,
    pub summary: String,
    pub checkout: String,
    pub base: String,
    pub diff: String,
    pub terminal: Option<String>,
    pub thread: String,
}

/// What a service said when it had no more for a run. A run has this only when all of it is known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    /// The profile that the run worked with. A new key alone doesn't change it.
    pub service: crate::tasks::ReviewProfile,
    /// In the words of the wire: the account or the model.
    pub scope: String,
    pub resets_at: u64,
}

/// A task that waits for the user, for the Inbox of Code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub task: crate::tasks::Task,
    /// The folder of its project.
    pub root: String,
    pub why: crate::board::CodeWait,
    /// Tasks that the same limit keeps from going on have an equal one.
    pub limit: Option<Limit>,
}

/// Only identifies the live batch. A replacement batch of the same task has another id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewHandle {
    pub task: String,
    pub batch: uuid::Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewRecovery {
    Current,
    Stop(ReviewHandle),
}

/// What the user at this computer does with the version of a task. It has no `Deserialize`, so that
/// no message, tool or phone can be read as one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkAction {
    /// Only look.
    Look,
    /// Every check of the project that is missing, one after the other. They run the code of this
    /// version with the rights of the user. After a check that Boki runs by itself, they are next.
    RunChecks { candidate: String },
    /// Ends the check that runs, and starts no other. Boki does not run them by itself either, until
    /// the user does.
    StopChecks,
    /// All reviewers who are missing. The goal and the change of this version go to the service of
    /// the model that is chosen for tasks.
    AskReviews { candidate: String },
    /// Ends the reviewer who works, and asks no other.
    StopReviews,
    /// Puts this version on the commit that its target has moved to, as [`Work::on_new_base`] says.
    /// No agent runs.
    #[cfg(target_os = "macos")]
    Rebase { candidate: String },
    /// The next run goes on from the content of this version.
    SendBack {
        request: String,
        candidate: String,
        reason: String,
        seen: Seen,
    },
    /// Only bytes selected in the desktop picker, never a path.
    #[cfg(target_os = "macos")]
    AttachScreenshot {
        request: String,
        candidate: String,
        seen: Seen,
        picture: Screenshot,
    },
    /// Takes this version. With `merge` it also goes into its branch, and stays accepted when that
    /// fails.
    #[cfg(target_os = "macos")]
    Accept {
        request: String,
        candidate: String,
        shown: Shown,
        merge: Option<Merge>,
    },
    /// Brings the version that was accepted into its branch.
    #[cfg(target_os = "macos")]
    Merge {
        candidate: String,
        shown: Shown,
        merge: Merge,
    },
    /// Looks again what came of a delivery that broke off. It writes nothing to the repository.
    #[cfg(target_os = "macos")]
    Settle { request: String },
    /// Gives up on finding that out.
    #[cfg(target_os = "macos")]
    GiveUp { request: String },
    /// Puts the accepted version at a branch of Boki on GitHub, and opens a pull request with these
    /// words. The change and the words can be read by everyone who can read the repository.
    #[cfg(target_os = "macos")]
    OpenPull {
        candidate: String,
        shown: Shown,
        /// The open one that gets the version instead, and keeps its words.
        number: Option<i32>,
        words: Words,
    },
    /// Asks GitHub how the pull request stands. It changes nothing there.
    #[cfg(target_os = "macos")]
    CheckPull,
    /// Stops waiting for what came of the last press, because GitHub can't be asked any more.
    #[cfg(target_os = "macos")]
    GiveUpPull,
    /// Has GitHub merge the pull request that the page has shown.
    #[cfg(target_os = "macos")]
    MergePull {
        candidate: String,
        shown: Shown,
        number: i32,
        method: crate::tasks::Method,
    },
    /// Removes the working copy of a version that was delivered, if nothing would be lost.
    #[cfg(target_os = "macos")]
    ClearCopy,
}

/// Everything about the work on a task but its run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Work {
    pub basis: Basis,
    pub verdict: Verdict,
    /// What Boki does by itself, and why, or why not.
    pub automatic: Automation,
    /// The user has asked for the checks, and this is what they wait for. None: nothing waits.
    pub checks_wait: Option<advance::Waits>,
    /// Why the checks that waited were not begun, until the user asks again.
    pub checks_refused: Option<String>,
    pub checking: Option<Checking>,
    pub reviewing: Option<Reviewing>,
    /// Seats that this process brings to an end. Nobody works on an open one that is not here.
    pub seats_held: Vec<String>,
    /// Why the result of its last check could not be kept, until another check begins.
    pub unkept: Option<String>,
    pub unkept_reviews: Vec<UnkeptReview>,
    /// None: there is no version, or it goes nowhere.
    #[cfg(target_os = "macos")]
    pub handover: Option<Handover>,
    /// None: the project wants no pull request for it, and there is none.
    #[cfg(target_os = "macos")]
    pub pull: Option<PullWork>,
    /// None: the target of the version has not moved, or nothing may be done about it now.
    pub on_new_base: Option<OnNewBase>,
    /// The changes of a version that Boki put on a new base. None: it is as its run left it.
    pub rebased: Option<String>,
}

/// What [`WorkAction::Rebase`] would come to now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OnNewBase {
    Fits {
        /// The change is exactly the same there.
        same: bool,
        /// So many reviews that count would go on counting.
        reviews: usize,
    },
    /// The change and the new base don't go together. Nothing comes of it.
    Conflict {
        /// The first of them, as Git names them, and how many there are.
        files: Vec<PathBuf>,
        file_count: usize,
        /// The project merges one of them with a program, and Boki runs none.
        program: bool,
    },
    /// The target has everything that the version changes.
    There,
    /// Why not. Another run could still do it.
    Cant(String),
}

impl Work {
    /// What a decision of the user about this has to name.
    pub fn seen(&self) -> Seen {
        Seen {
            task: self.basis.task.revision,
            record: self.basis.record.revision(),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn shown(&self) -> Shown {
        Shown {
            seen: self.seen(),
            project: self.basis.project.revision,
            rules: self.basis.rules.revision(),
        }
    }
}

/// A check that runs now, of any version of the task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checking {
    pub candidate: String,
    pub check: String,
    pub since: u64,
}

/// The reviewers reading a version of this task. The others wait, see
/// [`Missing::OpenReview`](crate::tasks::Missing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reviewing {
    pub candidate: String,
    /// When each [`Seat::id`](crate::tasks::Seat) started reading.
    pub reading: std::collections::BTreeMap<String, u64>,
}

/// A reviewer who came to an end, and Boki could not put that on record. What there is of an answer
/// can be read like that of any other. Boki tries again at its next start, and when the user stops
/// the reviews.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnkeptReview {
    pub seat: String,
    pub why: String,
}

/// What the ids of Boki's own reviewers begin with, before their number. No id of a bot has such a
/// letter in it.
pub const REVIEWER: &str = "boki/reviewer-";

use advance::Automation;
/// So many as are still missing. One who ended without an answer can be asked again.
pub(crate) fn reviewers(record: &Record, verdict: &Verdict) -> Vec<(usize, String)> {
    let mut busy: Vec<&str> = vec![];
    let mut wanted = 0;
    for missing in &verdict.missing {
        match missing {
            Missing::OpenReview(seat) => busy.push(&seat.reviewer),
            Missing::Reviews { needed, .. } => wanted = usize::from(*needed),
            _ => {}
        }
    }
    let judged = record.evidence().zip(&verdict.evidence);
    let version = verdict.candidate.as_ref();
    let its = |id: &str, evidence: &Evidence| {
        version.is_some_and(|it| {
            it.id == evidence.candidate || it.carried().iter().any(|carried| carried == id)
        })
    };
    busy.extend(judged.filter_map(
        |((id, evidence), judged)| match (&evidence.by, judged.worth) {
            (By::Agent(agent), Worth::Counts) if its(id, evidence) => Some(agent.id.as_str()),
            _ => None,
        },
    ));
    let free = (1..)
        .map(|number| format!("{REVIEWER}{number}"))
        .enumerate();
    let free = free.filter(|(_, id)| !busy.contains(&id.as_str()));
    free.take(wanted.saturating_sub(busy.len())).collect()
}

#[cfg(target_os = "macos")]
pub use deliver::{Handover, Leftover, Merge, Shown};

pub mod advance;
#[cfg(target_os = "macos")]
mod screenshot;
#[cfg(target_os = "macos")]
pub use screenshot::{Picture, Screenshot};
#[cfg(target_os = "macos")]
mod candidate;
#[cfg(target_os = "macos")]
mod checkout;
#[cfg(target_os = "macos")]
mod checks;
#[cfg(target_os = "macos")]
mod controller;
#[cfg(target_os = "macos")]
mod deliver;
#[cfg(target_os = "macos")]
pub(crate) mod device;
#[cfg(target_os = "macos")]
mod fence;
#[cfg(target_os = "macos")]
pub(crate) mod identity;
#[cfg(target_os = "macos")]
mod judge;
#[cfg(target_os = "macos")]
mod pull;
#[cfg(target_os = "macos")]
mod waits;
#[cfg(target_os = "macos")]
pub use pull::{Failed, Pending, Pull, PullWork, Words};
#[cfg(target_os = "macos")]
mod rebase;
#[cfg(target_os = "macos")]
pub(crate) mod review;
#[cfg(target_os = "macos")]
pub(crate) use controller::Controller;

pub(crate) fn owns(thread: &str) -> bool {
    thread.starts_with("code-")
}
