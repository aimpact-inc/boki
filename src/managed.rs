//! Local managed development. Only desktop commands can reach this module.
use serde::{Deserialize, Serialize};

/// Task id, task revision and execution generation. No project data is needed to stop.
pub type Active = (String, u64, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop(u64),
    Retry(u64),
    Inspect,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Preparing,
    Running,
    Stopping,
    Stopped,
    Failed,
    Uncertain,
    Review,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub generation: u64,
    pub phase: Phase,
    pub summary: String,
    pub checkout: String,
    pub base: String,
    pub diff: String,
    pub check: String,
    pub terminal: Option<String>,
    pub thread: String,
}

#[cfg(target_os = "macos")]
mod checkout;
#[cfg(target_os = "macos")]
mod controller;
#[cfg(target_os = "macos")]
pub(crate) mod device;
#[cfg(target_os = "macos")]
pub(crate) use controller::Controller;

pub(crate) fn owns(thread: &str) -> bool {
    thread.starts_with("code-")
}
