//! The coding agents that are installed on this computer, and which of them may work without asking.
//!
//! Only this computer's owner changes the second, at this computer. It lies in a file of its own next
//! to the device, where neither a phone nor the Host database reaches it.

use std::collections::BTreeSet;
use std::io::{ErrorKind, Read as _};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use byok_device::accounts::Accounts;
use byok_device::runtimes::{Candidate, Consent};
use byok_kernel::Executor;
use byok_platform::directory::Directory;
use byok_runtime::{AccountStatus, Launch, OpenError, UnavailableCause, probe};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::bridge::write_private_atomic;
use crate::store::{AgentState, LocalAgent};

const FILE: &str = "unattended-agents.json";
const MOST_BYTES: u64 = 16 * 1024;
/// An agent that has not answered by then has something wrong with it.
const LOOK_WITHIN: Duration = Duration::from_secs(45);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stored {
    schema_version: u32,
    agents: BTreeSet<String>,
}

pub struct LocalAgents {
    directory: Directory,
    state: Mutex<State>,
    consent: watch::Sender<Consent>,
}

#[derive(Default)]
struct State {
    /// `None` until the first look has ended.
    found: Option<Vec<LocalAgent>>,
    /// What the file holds.
    kept: BTreeSet<Executor>,
    /// Boki forgets these when it quits.
    until_quit: BTreeSet<Executor>,
}

impl State {
    fn consent(&self) -> Consent {
        Consent::Only(self.kept.union(&self.until_quit).cloned().collect())
    }
}

impl LocalAgents {
    pub fn open(device_dir: &Path) -> std::io::Result<Self> {
        let directory = Directory::open(device_dir)?;
        let kept = read(&directory).unwrap_or_else(|error| {
            // Without it every agent asks, so nothing is lost but a choice.
            log::error!("{FILE} cannot be read, so every agent asks again: {error}");
            BTreeSet::new()
        });
        let state = State {
            kept,
            ..State::default()
        };
        Ok(Self {
            directory,
            consent: watch::channel(state.consent()).0,
            state: Mutex::new(state),
        })
    }

    pub fn consent(&self) -> watch::Receiver<Consent> {
        self.consent.subscribe()
    }

    pub fn has_looked(&self) -> bool {
        self.state().found.is_some()
    }

    pub fn list(&self) -> Vec<LocalAgent> {
        let state = self.state();
        let mut agents = state.found.clone().unwrap_or_default();
        for agent in &mut agents {
            agent.without_asking = state.kept.iter().any(|id| id.as_str() == agent.id);
        }
        agents
    }

    /// The next turn begins with it.
    pub fn let_work_without_asking(&self, id: &str, may: bool) -> std::io::Result<()> {
        let id = Executor::new(id).map_err(std::io::Error::other)?;
        let mut state = self.state();
        let mut kept = state.kept.clone();
        if may {
            kept.insert(id);
        } else {
            kept.remove(&id);
        }
        let stored = Stored {
            schema_version: 1,
            agents: kept.iter().map(|id| id.as_str().to_owned()).collect(),
        };
        let bytes = serde_json::to_vec(&stored)?;
        write_private_atomic(&self.directory, FILE, "boki-unattended-agents", &bytes)?;
        state.kept = kept;
        self.consent.send_replace(state.consent());
        Ok(())
    }

    /// As [`let_work_without_asking`](Self::let_work_without_asking), until Boki quits.
    pub fn until_quit(&self, id: &str) -> std::io::Result<()> {
        let id = Executor::new(id).map_err(std::io::Error::other)?;
        let mut state = self.state();
        state.until_quit.insert(id);
        self.consent.send_replace(state.consent());
        Ok(())
    }

    /// What the agent `id` now says of its own sign-in.
    pub fn says(&self, id: &str, status: &AccountStatus) {
        let (subscribed, state) = match status {
            AccountStatus::SignedIn { subscription, .. } => (*subscription, AgentState::Ready),
            AccountStatus::SignedOut { .. } => (false, AgentState::SignedOut),
            AccountStatus::Unknown { .. } => return,
        };
        let mut all = self.state();
        let mut found = all.found.iter_mut().flatten();
        if let Some(agent) = found.find(|agent| agent.id == id)
            && matches!(agent.state, AgentState::Ready | AgentState::SignedOut)
        {
            agent.subscribed = subscribed;
            agent.state = state;
        }
    }

    /// Nothing on this computer can run an agent.
    pub fn none(&self) {
        self.state().found = Some(Vec::new());
    }

    /// Asks every agent that brings its own model whether it is here and signed in.
    pub async fn look(&self, candidates: Vec<Candidate>, accounts: &Accounts, launch: &Launch) {
        let looks = candidates
            .into_iter()
            .filter(|candidate| !candidate.runtime.descriptor().provider)
            .map(|candidate| look_at(candidate, accounts, launch.clone()));
        let found = futures_util::future::join_all(looks).await;
        self.state().found = Some(found.into_iter().flatten().collect());
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `None` when it is not installed.
async fn look_at(
    candidate: Candidate,
    accounts: &Accounts,
    mut launch: Launch,
) -> Option<LocalAgent> {
    let can = candidate.runtime.descriptor().clone();
    launch.executable = candidate.executable;
    // It only starts to say its version.
    launch.without_asking = can.only_without_asking;
    let mut agent = LocalAgent {
        id: can.id.as_str().to_owned(),
        version: None,
        state: AgentState::Ready,
        subscribed: false,
        never_asks: can.only_without_asking,
        can_only_read: can.read_only,
        effort: can.effort,
        without_asking: false,
    };
    match timeout(LOOK_WITHIN, probe(&*candidate.runtime, launch.clone())).await {
        Ok(Ok(found)) => {
            agent.version = found.version;
            launch.executable = Some(found.executable);
        }
        Ok(Err(OpenError::Unavailable(why))) if why.cause == UnavailableCause::NotInstalled => {
            return None;
        }
        Ok(Err(OpenError::Unavailable(why))) if why.cause == UnavailableCause::TooOld => {
            agent.state = AgentState::TooOld;
            return Some(agent);
        }
        broken => {
            log::warn!("{} does not start: {broken:?}", agent.id);
            agent.state = AgentState::Broken;
            return Some(agent);
        }
    }
    if can.accounts.is_some() {
        let status = accounts.probe_status(&*candidate.runtime, None, launch);
        match timeout(LOOK_WITHIN, status).await {
            Ok(Ok(AccountStatus::SignedIn { subscription, .. })) => agent.subscribed = subscription,
            Ok(Ok(AccountStatus::SignedOut { .. })) => agent.state = AgentState::SignedOut,
            // It may work all the same, but nobody chooses it for the owner.
            Ok(Ok(AccountStatus::Unknown { .. }) | Err(_)) | Err(_) => {}
        }
    }
    Some(agent)
}

fn read(directory: &Directory) -> std::io::Result<BTreeSet<Executor>> {
    let mut bytes = Vec::new();
    match directory.open_file(Path::new(FILE)) {
        Ok(file) => file.take(MOST_BYTES).read_to_end(&mut bytes)?,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let stored: Stored = serde_json::from_slice(&bytes)?;
    if stored.schema_version != 1 {
        return Err(std::io::Error::other("another version wrote it"));
    }
    let agents = stored.agents.iter().map(|id| Executor::new(id.as_str()));
    agents
        .collect::<Result<_, _>>()
        .map_err(std::io::Error::other)
}
