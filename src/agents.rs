//! The coding agents that are installed on this computer, and which of them may work without asking.
//!
//! Only this computer's owner changes the second, at this computer. It lies in a file of its own next
//! to the device, where neither a phone nor the Host database reaches it.

use std::collections::BTreeSet;
use std::io::{ErrorKind, Read as _};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use byok_device::accounts::Accounts;
use byok_device::runtimes::{Candidate, Consent};
use byok_kernel::Executor;
use byok_platform::directory::Directory;
use byok_runtime::{
    AccountStatus, Descriptor, Found, Launch, OpenError, Runtime, Session, UnavailableCause, probe,
};
use oar::local::{Agent, SearchPath};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::bridge::write_private_atomic;
use crate::store::{AgentAccess, AgentState, LocalAgent};

const FILE: &str = "unattended-agents.json";
const MOST_BYTES: u64 = 16 * 1024;
/// An agent that has not answered by then has something wrong with it.
const LOOK_WITHIN: Duration = Duration::from_secs(45);

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stored {
    schema_version: u32,
    agents: BTreeSet<Executor>,
    #[serde(default)]
    for_tasks: BTreeSet<Executor>,
    // Older grants authorized tasks alone. Never infer permission to lead a Bot from them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    for_main: BTreeSet<Executor>,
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
    grants: Stored,
    /// Boki forgets these when it quits.
    until_quit: BTreeSet<Executor>,
}

impl State {
    fn consent(&self) -> Consent {
        Consent::Only(
            self.grants
                .agents
                .union(&self.until_quit)
                .cloned()
                .collect(),
        )
    }
}

impl LocalAgents {
    pub fn open(device_dir: &Path) -> std::io::Result<Self> {
        let directory = Directory::open(device_dir)?;
        let grants = read(&directory).unwrap_or_else(|error| {
            // Without it no agent has a permission, so nothing is lost but a choice.
            log::error!("{FILE} cannot be read, so every agent needs its switch again: {error}");
            Default::default()
        });
        let state = State {
            grants,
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
            let grants = &state.grants;
            let allowed = if agent.never_asks {
                &grants.agents
            } else {
                &grants.for_tasks
            };
            let contains = |ids: &BTreeSet<Executor>| ids.iter().any(|id| id.as_str() == agent.id);
            agent.access = if !contains(allowed) {
                AgentAccess::Off
            } else if contains(&grants.for_main) {
                AgentAccess::MainAndTasks
            } else {
                AgentAccess::Tasks
            };
        }
        agents
    }

    pub fn set_access(&self, id: &str, access: AgentAccess) -> std::io::Result<bool> {
        let mut state = self.state();
        let mut grants = state.grants.clone();
        let executor = Executor::new(id).map_err(std::io::Error::other)?;
        // Never carry unattended consent across a change of driver capabilities.
        grants.agents.remove(&executor);
        grants.for_tasks.remove(&executor);
        grants.for_main.remove(&executor);
        if access != AgentAccess::Off {
            let mut found = state.found.iter().flatten();
            let Some(agent) = found.find(|agent| {
                agent.id == id && !agent.can_only_read && agent.state == AgentState::Ready
            }) else {
                return Ok(false);
            };
            if access == AgentAccess::MainAndTasks {
                grants.for_main.insert(executor.clone());
            }
            if agent.never_asks {
                grants.agents.insert(executor);
            } else {
                grants.for_tasks.insert(executor);
            }
        }
        grants.schema_version = 1;
        let bytes = serde_json::to_vec(&grants)?;
        write_private_atomic(&self.directory, FILE, "boki-unattended-agents", &bytes)?;
        state.grants = grants;
        self.consent.send_replace(state.consent());
        Ok(true)
    }

    /// The agent works without asking until Boki quits.
    pub fn until_quit(&self, id: &str) -> std::io::Result<()> {
        let id = Executor::new(id).map_err(std::io::Error::other)?;
        let mut state = self.state();
        state.until_quit.insert(id);
        self.consent.send_replace(state.consent());
        Ok(())
    }

    /// What the agent `id` now says of its own sign-in.
    pub fn says(&self, id: &str, status: &AccountStatus) {
        let mut state = self.state();
        if let Some(agent) = state
            .found
            .iter_mut()
            .flatten()
            .find(|agent| agent.id == id)
        {
            set_status(agent, status);
        }
    }

    /// Nothing on this computer can run an agent.
    pub fn none(&self) {
        self.state().found = Some(Vec::new());
    }

    /// Asks every agent that brings its own model whether it is here and signed in.
    pub async fn look(
        &self,
        candidates: Vec<Candidate>,
        accounts: &Accounts,
        launch: &Launch,
        inventory: bool,
    ) {
        let looks = candidates
            .into_iter()
            .filter(|candidate| !candidate.runtime.descriptor().provider)
            .map(|candidate| look_at(candidate, accounts, launch.clone()));
        let found = futures_util::future::join_all(looks).await;
        let mut found: Vec<_> = found.into_iter().flatten().collect();
        if inventory {
            // SearchPath only inspects files. Never run an unsupported CLI to infer a login.
            let search = SearchPath::new(&Default::default());
            for &profile in Agent::ALL {
                if !found
                    .iter()
                    .any(|agent| Agent::parse(&agent.id) == Some(profile))
                    && search.find(profile).is_some()
                {
                    found.push(LocalAgent {
                        id: profile.id().into(),
                        version: None,
                        state: AgentState::DetectedOnly,
                        subscribed: false,
                        never_asks: false,
                        can_only_read: false,
                        effort: false,
                        access: AgentAccess::Off,
                        can_resume: false,
                    });
                }
            }
        }
        self.state().found = Some(found);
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
        access: AgentAccess::Off,
        can_resume: can.resume,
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
        _ => {
            log::warn!("{} did not complete its version probe", agent.id);
            agent.state = AgentState::Broken;
            return Some(agent);
        }
    }
    if can.accounts.is_some() {
        let status = accounts.probe_status(&*candidate.runtime, None, launch);
        match timeout(LOOK_WITHIN, status).await {
            Ok(Ok(status)) => set_status(&mut agent, &status),
            _ => agent.state = AgentState::Unknown,
        }
    }
    Some(agent)
}

fn read(directory: &Directory) -> std::io::Result<Stored> {
    let mut bytes = Vec::new();
    match directory.open_file(Path::new(FILE)) {
        Ok(file) => file.take(MOST_BYTES).read_to_end(&mut bytes)?,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(error),
    };
    let stored: Stored = serde_json::from_slice(&bytes)?;
    if stored.schema_version != 1 {
        return Err(std::io::Error::other("another version wrote it"));
    }
    if !stored.agents.is_disjoint(&stored.for_tasks)
        || stored
            .for_main
            .iter()
            .any(|id| !stored.agents.contains(id) && !stored.for_tasks.contains(id))
    {
        return Err(std::io::Error::other("inconsistent local agent grants"));
    }
    Ok(stored)
}

fn set_status(agent: &mut LocalAgent, status: &AccountStatus) {
    // Only a new installation probe can clear a failed or missing driver.
    if matches!(
        agent.state,
        AgentState::TooOld | AgentState::Broken | AgentState::DetectedOnly
    ) {
        return;
    }
    agent.state = match status {
        AccountStatus::SignedIn {
            subscription: true, ..
        } => AgentState::Ready,
        AccountStatus::SignedIn {
            subscription: false,
            ..
        } => AgentState::NonSubscription,
        AccountStatus::SignedOut { .. } => AgentState::SignedOut,
        AccountStatus::Unknown { .. } => AgentState::Unknown,
    };
    agent.subscribed = agent.state == AgentState::Ready;
}

// DeviceDefault preserves the CLI's own model. The worker must still recheck the
// subscription at session start, even if the account changed since discovery.
struct SubscriptionRuntime(Arc<dyn Runtime>);

pub(crate) fn for_execution(mut candidate: Candidate) -> Candidate {
    let descriptor = candidate.runtime.descriptor();
    if descriptor.subscription && !descriptor.provider {
        candidate.runtime = Arc::new(SubscriptionRuntime(candidate.runtime));
    }
    candidate
}

#[async_trait::async_trait]
impl Runtime for SubscriptionRuntime {
    fn descriptor(&self) -> &Descriptor {
        self.0.descriptor()
    }

    async fn probe(&self, launch: Launch) -> Result<Found, OpenError> {
        self.0.probe(launch).await
    }

    async fn start(&self, launch: Launch) -> Result<Session, OpenError> {
        let (_open, ended) = watch::channel(false);
        self.start_unless(launch, ended).await
    }

    async fn start_unless(
        &self,
        launch: Launch,
        ended: watch::Receiver<bool>,
    ) -> Result<Session, OpenError> {
        byok_runtime::open_unless(
            &*self.0,
            Launch {
                subscription: true,
                ..launch
            },
            ended,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_refresh_does_not_clear_a_failed_installation_probe() {
        let tmp = tempfile::tempdir().unwrap();
        let agents = LocalAgents::open(&tmp.path().canonicalize().unwrap()).unwrap();
        for state in [
            AgentState::TooOld,
            AgentState::Broken,
            AgentState::DetectedOnly,
        ] {
            agents.state().found = Some(vec![LocalAgent {
                id: "claude".into(),
                version: None,
                state,
                subscribed: false,
                can_only_read: true,
                never_asks: false,
                effort: false,
                access: AgentAccess::Off,
                can_resume: true,
            }]);
            agents.says(
                "claude",
                &AccountStatus::SignedIn {
                    subscription: true,
                    identity: None,
                },
            );
            let updated = agents.list().pop().unwrap();
            assert_eq!(updated.state, state);
            assert!(!updated.works_unchosen());
        }
    }
}
