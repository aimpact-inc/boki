//! Worker drivers for the local ACP profiles without an OAR SDK session adapter.
//! BYOK owns the work tree, gateway grants and approval lifecycle.
mod peer;

use async_trait::async_trait;
use byok_platform::process_tree::ProcessTrees;
use byok_runtime::{
    Control, ControlError, Descriptor, Event, Found, Launch, OpenError, Runtime, Session,
    SessionRef, StillRunning, TurnEnd, Unavailable, UnavailableCause, UserInput,
};
use byok_worker::Driver;
use oar::local::{Agent, SearchPath};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

struct Profile {
    agent: Agent,
    args: &'static [&'static str],
    env: &'static [(&'static str, &'static str)],
    // Hermes accepts ACP HTTP servers but omits mcpCapabilities in initialize.
    implicit_http: bool,
}

const CURSOR: Profile = Profile {
    agent: Agent::Cursor,
    args: &["--disable-auto-update", "acp"],
    env: &[],
    implicit_http: false,
};
const DEEPSEEK: Profile = Profile {
    agent: Agent::Dsh,
    args: &["--profile", "acp"],
    env: &[],
    implicit_http: false,
};
const HERMES: Profile = Profile {
    agent: Agent::Hermes,
    args: &["acp"],
    env: &[],
    implicit_http: true,
};
const OMP: Profile = Profile {
    agent: Agent::Omp,
    args: &["acp"],
    env: &[("PI_NO_PTY", "1")],
    implicit_http: false,
};

impl Profile {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            id: byok_kernel::Executor::new(self.agent.id()).expect("registered CLI id"),
            steer: false,
            resume: false,
            mcp_servers: true,
            tool_gate: false,
            provider_key: false,
            effort: false,
            instructions: true,
            file_scope: false,
            read_only: false,
            provider: false,
            usage_per_request: false,
            subscription: false,
            images: false,
            skills: false,
            search: false,
            search_capability: None,
            accounts: None,
            prepare_input: false,
            only_without_asking: true,
        }
    }
}

pub fn drivers() -> [Driver; 4] {
    macro_rules! driver {
        ($profile:ident) => {
            Driver {
                descriptor: $profile.descriptor(),
                runtime: |trees| {
                    Box::new(Cli {
                        profile: &$profile,
                        descriptor: $profile.descriptor(),
                        trees,
                    })
                },
            }
        };
    }
    [
        driver!(CURSOR),
        driver!(DEEPSEEK),
        driver!(HERMES),
        driver!(OMP),
    ]
}

struct Cli {
    profile: &'static Profile,
    descriptor: Descriptor,
    trees: Arc<ProcessTrees>,
}

#[async_trait]
impl Runtime for Cli {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }

    async fn probe(&self, launch: Launch) -> Result<Found, OpenError> {
        let search = SearchPath::new(&Default::default());
        let executable = launch
            .executable
            .or_else(|| search.find(self.profile.agent))
            .filter(|p| p.is_absolute() && p.is_file())
            .ok_or_else(|| {
                OpenError::Unavailable(Unavailable {
                    cause: UnavailableCause::NotInstalled,
                    reason: "CLI not installed".into(),
                })
            })?;
        let mut env = oar::Environment::default();
        env.insert(
            "PATH".into(),
            Some(
                search
                    .child_path()
                    .into_string()
                    .map_err(|_| OpenError::Failed("Invalid CLI search path.".into()))?,
            ),
        );
        let version = oar::local::Pool::default()
            .version(&executable, &env, Duration::from_secs(8))
            .await
            .map_err(|_| OpenError::Failed("CLI version check failed".into()))?;
        if version.trim().is_empty() {
            return Err(OpenError::Failed("CLI version unavailable.".into()));
        }
        Ok(Found {
            executable,
            version: Some(version),
        })
    }

    async fn start(&self, launch: Launch) -> Result<Session, OpenError> {
        let mut peer = peer::Peer::open(&self.trees, self.profile, launch).await?;
        let session = SessionRef(peer.id().to_string());
        let (tx, mut requests) = mpsc::channel(4);
        let (send, events) = mpsc::channel(256);
        let (shutdown, mut exit) = watch::channel(false);
        let (finished, closed) = watch::channel(None);
        tokio::spawn(async move {
            let mut pending = None;
            let mut cancel_at = None;
            let run = async {
                loop {
                    tokio::select! {
                        command = requests.recv() => match command {
                            None => break,
                            Some(Request::Prompt(input, ack)) => {
                                if pending.is_some() {
                                    let _ = ack.send(Err(ControlError::Busy));
                                    continue;
                                }
                                let Ok(id) = peer.prompt(input).await else {
                                    let _ = ack.send(Err(ControlError::Closed));
                                    break;
                                };
                                pending = Some(id);
                                let _ = ack.send(Ok(()));
                            }
                            Some(Request::Stop(ack)) => {
                                if pending.is_none() {
                                    let _ = ack.send(Err(ControlError::NotRunning));
                                    continue;
                                }
                                let _ = ack.send(Ok(()));
                                if cancel_at.is_none() {
                                    cancel_at = Some(tokio::time::Instant::now() + Duration::from_secs(3));
                                    if peer.cancel().await.is_err() {
                                        let _ = send.send(Event::TurnEnded(TurnEnd::Interrupted)).await;
                                        break;
                                    }
                                }
                            }
                        },
                        frame = peer.next() => {
                            let stopping = cancel_at.is_some();
                            match peer.receive(frame, pending, stopping, &send).await {
                                Ok(None) => {}
                                Ok(Some(end)) => {
                                    pending = None;
                                    let end = if cancel_at.take().is_some() { TurnEnd::Interrupted } else { end };
                                    if send.send(Event::TurnEnded(end)).await.is_err() {
                                        break;
                                    }
                                }
                                Err(()) => {
                                    if pending.is_some() {
                                        let end = if stopping {
                                            TurnEnd::Interrupted
                                        } else {
                                            peer::failed("The local agent disconnected.")
                                        };
                                        let _ = send.send(Event::TurnEnded(end)).await;
                                    }
                                    break;
                                }
                            }
                        },
                        _ = async { if let Some(at) = cancel_at { tokio::time::sleep_until(at).await } },
                            if cancel_at.is_some() => {
                            let _ = send.send(Event::TurnEnded(TurnEnd::Interrupted)).await;
                            break;
                        }
                    }
                }
            };
            tokio::select! { _ = exit.changed() => {}, _ = run => {} }
            drop(requests);
            drop(send);
            let _ = finished.send(Some(peer.close().await));
        });
        Ok(Session {
            events,
            control: Arc::new(Handle {
                session,
                tx,
                shutdown,
                closed,
            }),
        })
    }
}

type Reply = oneshot::Sender<Result<(), ControlError>>;
enum Request {
    Prompt(String, Reply),
    Stop(Reply),
}

#[derive(Debug)]
struct Handle {
    session: SessionRef,
    tx: mpsc::Sender<Request>,
    shutdown: watch::Sender<bool>,
    closed: watch::Receiver<Option<Result<(), StillRunning>>>,
}

impl Handle {
    async fn request(&self, build: impl FnOnce(Reply) -> Request) -> Result<(), ControlError> {
        if *self.shutdown.borrow() {
            return Err(ControlError::Closed);
        }
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(build(tx))
            .await
            .map_err(|_| ControlError::Closed)?;
        rx.await.unwrap_or(Err(ControlError::Closed))
    }
}

#[async_trait]
impl Control for Handle {
    fn session_ref(&self) -> SessionRef {
        self.session.clone()
    }
    async fn prompt(&self, input: UserInput) -> Result<(), ControlError> {
        if !input.images.is_empty() {
            return Err(ControlError::Unsupported);
        }
        self.request(move |ack| Request::Prompt(input.text, ack))
            .await
    }
    async fn steer(&self, _: UserInput) -> Result<(), ControlError> {
        Err(ControlError::Unsupported)
    }
    async fn interrupt(&self) -> Result<(), ControlError> {
        self.request(Request::Stop).await
    }
    async fn close(&self) -> Result<(), StillRunning> {
        self.shutdown.send_replace(true);
        let mut closed = self.closed.clone();
        let result = closed
            .wait_for(Option::is_some)
            .await
            .map_err(|_| StillRunning("CLI cleanup did not complete".into()))?;
        result.clone().expect("closed result")
    }
}
