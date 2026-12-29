//! Local managed development. Only desktop commands can reach this module.
use serde::{Deserialize, Serialize};

use crate::tasks::{Basis, Seen, Verdict};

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

/// What the user at this computer does with the version of a task. It has no `Deserialize`, so that
/// no message, tool or phone can be read as one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkAction {
    /// Only look.
    Look,
    /// Every check of the project that is missing, one after the other. They run the code of this
    /// version with the rights of the user.
    RunChecks { candidate: String },
    /// Ends the check that runs, and starts no other.
    StopChecks,
    /// The next run goes on from the content of this version.
    SendBack {
        request: String,
        candidate: String,
        reason: String,
        seen: Seen,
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
    /// Removes the working copy of a version that was delivered, if nothing would be lost.
    #[cfg(target_os = "macos")]
    ClearCopy,
}

/// Everything about the work on a task but its run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Work {
    pub basis: Basis,
    pub verdict: Verdict,
    pub checking: Option<Checking>,
    /// None: there is no version, or it goes nowhere.
    #[cfg(target_os = "macos")]
    pub handover: Option<Handover>,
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
            rules: self.basis.rules.as_ref().map_or(0, |it| it.revision),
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

#[cfg(target_os = "macos")]
pub use deliver::{Handover, Leftover, Merge, Shown};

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
mod judge;
#[cfg(target_os = "macos")]
pub(crate) use controller::Controller;

pub(crate) fn owns(thread: &str) -> bool {
    thread.starts_with("code-")
}
