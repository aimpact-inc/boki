//! Local managed development. Only desktop commands can reach this module.
use serde::{Deserialize, Serialize};

use crate::tasks::{Basis, Seen, Verdict};

/// Task id, task revision and execution generation. No project data is needed to stop.
pub type Active = (String, u64, u64);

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
}

/// Everything about the work on a task but its run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Work {
    pub basis: Basis,
    pub verdict: Verdict,
    pub checking: Option<Checking>,
    /// Why the result of its last check could not be kept, until another check begins.
    pub unkept: Option<String>,
}

impl Work {
    /// What a decision of the user about this has to name.
    pub fn seen(&self) -> Seen {
        Seen {
            task: self.basis.task.revision,
            record: self.basis.record.revision(),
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
mod candidate;
#[cfg(target_os = "macos")]
mod checkout;
#[cfg(target_os = "macos")]
mod checks;
#[cfg(target_os = "macos")]
mod controller;
#[cfg(target_os = "macos")]
pub(crate) mod device;
#[cfg(target_os = "macos")]
mod judge;
#[cfg(target_os = "macos")]
pub(crate) use controller::Controller;

pub(crate) fn owns(thread: &str) -> bool {
    thread.starts_with("code-")
}
