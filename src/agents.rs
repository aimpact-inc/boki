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
    AccountStatus, Descriptor, DetectedAgent, Found, Launch, OpenError, Runtime, Session,
    UnavailableCause, probe,
};
use byok_wire::v9::offer::ModelId;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::bridge::write_private_atomic;
use crate::store::{AgentModel, AgentState, LocalAgent};

const FILE: &str = "unattended-agents.json";
const MOST_BYTES: u64 = 16 * 1024;
/// An agent that has not answered by then has something wrong with it.
const LOOK_WITHIN: Duration = Duration::from_secs(45);

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stored {
    schema_version: u32,
    agents: BTreeSet<Executor>,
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
            agent.allowed =
                agent.never_asks && state.grants.agents.iter().any(|id| id.as_str() == agent.id);
        }
        agents
    }

    /// Enables or disables an agent that cannot ask before acting (covering both main chat and
    /// tasks). Agents that enforce their own permission rules need no switch and return `false`.
    pub fn allow(&self, id: &str, may: bool) -> std::io::Result<bool> {
        let mut state = self.state();
        let mut found = state.found.iter().flatten();
        let Some(_agent) = found.find(|agent| {
            agent.id == id && agent.never_asks && (!may || agent.state == AgentState::Ready)
        }) else {
            return Ok(false);
        };
        let executor = Executor::new(id).map_err(std::io::Error::other)?;
        let mut grants = state.grants.clone();
        if may {
            grants.agents.insert(executor);
        } else {
            grants.agents.remove(&executor);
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

    /// Asks every agent that brings its own model whether it is here and signed in. `said` hears
    /// what each one answers to the latter.
    pub async fn look(
        &self,
        candidates: Vec<Candidate>,
        accounts: &Accounts,
        launch: &Launch,
        detected: Vec<DetectedAgent>,
        said: impl Fn(&str, &AccountStatus),
    ) {
        let looks = candidates
            .into_iter()
            .filter(|candidate| {
                let driver = candidate.runtime.descriptor();
                !driver.provider && driver.id.as_str() != LocalAgent::RETIRED_CURSOR
            })
            .map(|candidate| look_at(candidate, accounts, launch.clone(), &said));
        let found = futures_util::future::join_all(looks).await;
        let mut found: Vec<_> = found.into_iter().flatten().collect();
        // The last list serves until the agent has given another one.
        for before in self.list() {
            if let Some(agent) = found.iter_mut().find(|agent| agent.id == before.id) {
                agent.models = before.models;
            }
        }
        for profile in detected {
            let id = profile.id.as_str();
            // Worker inventory also includes installed CLIs that have no driver.
            if id != LocalAgent::RETIRED_CURSOR && !found.iter().any(|agent| agent.id == id) {
                found.push(LocalAgent {
                    id: id.to_owned(),
                    version: None,
                    state: AgentState::DetectedOnly,
                    subscribed: false,
                    never_asks: false,
                    can_only_read: false,
                    effort: false,
                    allowed: false,
                    can_resume: false,
                    models: Vec::new(),
                });
            }
        }
        self.state().found = Some(found);
    }

    /// Asks the agents that [`look`](Self::look) has found ready for their models, and calls `changed`
    /// after each answer. Some need half a minute, so no turn waits for it.
    pub async fn list_models(
        &self,
        candidates: Vec<Candidate>,
        launch: &Launch,
        changed: impl Fn(),
    ) {
        let ready = self
            .list()
            .into_iter()
            .filter(|a| a.state == AgentState::Ready);
        let ready: BTreeSet<_> = ready.map(|agent| agent.id).collect();
        let lists = candidates.into_iter().map(|candidate| {
            let (ready, changed) = (&ready, &changed);
            async move {
                let id = candidate.runtime.descriptor().id.as_str();
                if !ready.contains(id) {
                    return;
                }
                let mut launch = launch.clone();
                launch.executable = candidate.executable;
                let models = match candidate.runtime.models(launch).await {
                    Ok(models) => models,
                    Err(why) => {
                        log::info!("{id} lists no models: {why}");
                        return;
                    }
                };
                let models = models.into_iter().filter(|m| ModelId::new(&m.id).is_ok());
                let models = models.map(|m| AgentModel {
                    name: m.name.unwrap_or_else(|| m.id.clone()).into(),
                    id: m.id,
                    efforts: m.effort_levels,
                    default_effort: m.default_effort,
                    is_default: m.is_default,
                });
                let models = models.collect();
                let mut state = self.state();
                let mut found = state.found.iter_mut().flatten();
                if let Some(agent) = found.find(|agent| agent.id == id) {
                    agent.models = models;
                }
                drop(state);
                changed();
            }
        });
        futures_util::future::join_all(lists).await;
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
    said: &impl Fn(&str, &AccountStatus),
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
        allowed: false,
        can_resume: can.resume,
        models: Vec::new(),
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
    // Grok Build verifies its own sign-in but does not support managed accounts.
    if can.accounts.is_some() || agent.id == LocalAgent::GROK_BUILD {
        let status = accounts.probe_status(&*candidate.runtime, None, launch);
        match timeout(LOOK_WITHIN, status).await {
            Ok(Ok(status)) => {
                said(&agent.id, &status);
                set_status(&mut agent, &status);
            }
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
        AccountStatus::SignedIn { .. } if agent.id == LocalAgent::GROK_BUILD => AgentState::Ready,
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
    agent.subscribed = matches!(
        status,
        AccountStatus::SignedIn {
            subscription: true,
            ..
        }
    );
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
                allowed: false,
                can_resume: true,
                models: Vec::new(),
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
