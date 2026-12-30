//! Start the Device's Pi worker once under the core that was verified for this attempt.
//! The terminal owns the process, not its byte stream. Only the Device sees the worker pipe.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use byok_device::executions::Work;
use byok_runtime::{
    Control, ControlError, Descriptor, Found, Launch as AgentLaunch, OpenError, Runtime, Session,
    SessionRef, StillRunning, UserInput,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;
use tokio::sync::{MutexGuard, watch};
use tokio::time::{sleep, timeout};

use crate::code::hc::{CoreCall, Fault, call_on};
use crate::managed::Controller;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Launch {
    pub core_id: String,
    pub socket: PathBuf,
    pub task: String,
    pub attempt: String,
    pub checkout: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Receipt {
    pub address: String,
    pub created_ms: u64,
    pub pid: Option<u32>,
    pub finished: bool,
    pub exit_code: Option<i32>,
}

#[derive(Deserialize)]
struct Terminal {
    address: String,
    created_ms: u64,
    pid: Option<u32>,
    name: Option<String>,
    labels: BTreeMap<String, String>,
    cwd: PathBuf,
    state: String,
    exit_code: Option<i32>,
}

const IDENTITY: &str = "The managed terminal no longer matches this attempt.";
const UNKNOWN: &str = "Unable to confirm the managed terminal on its original core.";

impl Launch {
    fn name(&self) -> String {
        let digest = crate::board::sha256_hex(self.attempt.as_bytes());
        format!("boki-{}", &digest[..24])
    }

    fn labels(&self) -> BTreeMap<&str, &str> {
        BTreeMap::from([
            ("boki-task", self.task.as_str()),
            ("boki-attempt", self.attempt.as_str()),
        ])
    }

    fn check(&self, terminal: Terminal) -> Result<Receipt, String> {
        if terminal.name.as_deref() != Some(&self.name())
            || terminal.address.is_empty()
            || terminal.address.contains('/')
            || terminal.cwd != self.checkout
            || self
                .labels()
                .iter()
                .any(|(k, v)| terminal.labels.get(*k).map(String::as_str) != Some(v))
        {
            return Err(IDENTITY.into());
        }
        Ok(Receipt {
            address: terminal.address,
            created_ms: terminal.created_ms,
            pid: terminal.pid,
            finished: match terminal.state.as_str() {
                "live" => false,
                "finished" => true,
                _ => return Err(UNKNOWN.into()),
            },
            exit_code: terminal.exit_code,
        })
    }

    async fn terminal(&self, method: &str, params: Value) -> Result<Receipt, String> {
        let terminal = call_on(&self.socket, &self.core_id, method, &params)
            .await
            .map_err(|_| UNKNOWN.to_owned())?;
        self.check(terminal)
    }
}

/// An absent receipt is not proof of completion. A reconnect may discover an attempt even if the
/// desktop died between launching it and recording its address.
pub async fn inspect(launch: &Launch) -> Result<Option<Receipt>, String> {
    #[derive(Deserialize)]
    struct List {
        terminals: Vec<Terminal>,
    }

    let params = json!({"all":true, "labels":launch.labels()});
    let list: List = call_on(&launch.socket, &launch.core_id, "terminal.list", &params)
        .await
        .map_err(|_| UNKNOWN.to_owned())?;
    let mut matching = list.terminals.into_iter();
    let first = matching.next();
    if matching.next().is_some() {
        return Err(IDENTITY.into());
    }
    first.map(|t| launch.check(t)).transpose()
}

async fn current(launch: &Launch, receipt: &Receipt) -> Result<Receipt, String> {
    let result = launch
        .terminal("terminal.get", json!({"terminal":receipt.address}))
        .await?;
    if result.address != receipt.address
        || result.created_ms != receipt.created_ms
        || result.pid != receipt.pid
    {
        return Err(IDENTITY.into());
    }
    Ok(result)
}

/// The host normally cancels through BYOK. Only a matching receipt may target a remaining process.
/// Core-local terminal addresses never refer to another terminal during a core's lifetime.
pub async fn stop(launch: &Launch, receipt: &Receipt) -> Result<(), String> {
    let active = current(launch, receipt).await?;
    if active.finished {
        return Ok(());
    }
    if receipt.finished || receipt.pid.is_none() {
        return Err(IDENTITY.into());
    }
    launch
        .terminal("terminal.kill", json!({"terminal":receipt.address}))
        .await?;
    ended(launch, receipt).await.map_err(|e| e.0)
}

async fn ended(launch: &Launch, receipt: &Receipt) -> Result<(), StillRunning> {
    timeout(Duration::from_secs(5), async {
        loop {
            if current(launch, receipt)
                .await
                .map_err(StillRunning)?
                .finished
            {
                return Ok(());
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| Err(StillRunning(UNKNOWN.into())))
}

/// Only a scoped, approval-gated thread can use the managed path. The normal Device sets its
/// per-attempt tool gate just before opening the runtime.
pub fn bind(
    work: &mut Work,
    launch: &Launch,
    worker: &Path,
    owner: Arc<Controller>,
    thread: &str,
) -> Result<(), String> {
    let can = work.runtime.descriptor();
    let mut writers = work
        .launch
        .file_scope
        .iter()
        .flatten()
        .filter(|root| root.writable);
    if can.id.as_str() != "pi"
        || !can.file_scope
        || !can.tool_gate
        || !work.host_approves
        || work.own_rules
        || work.launch.without_asking
        || work.launch.cwd != launch.checkout
        || writers.next().map(|root| &root.path) != Some(&launch.checkout)
        || writers.next().is_some()
        || !worker.is_absolute()
    {
        return Err("Managed tasks require Pi with tool approval and a bound worktree.".into());
    }
    work.runtime = Arc::new(Managed {
        inner: work.runtime.clone(),
        launch: launch.clone(),
        program: worker.to_owned(),
        owner,
        thread: thread.to_owned(),
    });
    Ok(())
}

struct Managed {
    inner: Arc<dyn Runtime>,
    launch: Launch,
    program: PathBuf,
    owner: Arc<Controller>,
    thread: String,
}

fn failed(reason: impl ToString) -> OpenError {
    OpenError::Failed(reason.to_string())
}

impl Managed {
    async fn start_worker(
        &self,
        dir: &Path,
        proxy_pid: i32,
        turn: MutexGuard<'_, ()>,
    ) -> Result<Receipt, OpenError> {
        let params = json!({
            "argv": [self.program, "--hc-worker", dir, proxy_pid.to_string()],
            "cwd": self.launch.checkout,
            "name": self.launch.name(),
            "labels": self.launch.labels(),
            "no_parent":true, "no_notify":true,
        });
        let call = CoreCall::open(&self.launch.socket, &self.launch.core_id)
            .await
            .map_err(|_| failed("Cannot reach the original core."))?;
        self.owner
            .dispatch(turn, &self.thread, &self.launch, async {
                match call.send("terminal.run", &params).await {
                    Ok(terminal) => Ok(self.launch.check(terminal).map_err(StillRunning)?),
                    Err(Fault::Refused) => {
                        Err(failed("The core refused to start the managed terminal."))
                    }
                    Err(_) => Err(StillRunning(UNKNOWN.into()).into()),
                }
            })
            .await
    }
}

#[async_trait]
impl Runtime for Managed {
    fn descriptor(&self) -> &Descriptor {
        self.inner.descriptor()
    }

    async fn probe(&self, launch: AgentLaunch) -> Result<Found, OpenError> {
        self.inner.probe(launch).await
    }

    async fn start(&self, launch: AgentLaunch) -> Result<Session, OpenError> {
        let (_live, ended) = watch::channel(false);
        self.start_unless(launch, ended).await
    }

    async fn start_unless(
        &self,
        mut launch: AgentLaunch,
        cancelled: watch::Receiver<bool>,
    ) -> Result<Session, OpenError> {
        if launch.tool_gate.is_none() || launch.cwd != self.launch.checkout {
            return Err(failed("The worker lost its approval gate or checkout."));
        }
        // macOS limits Unix socket paths to 103 bytes. Keep the private rendezvous outside the
        // checkout and short even when the scratch directory of this session has a long path.
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .prefix("boki-hc-")
            .tempdir_in("/tmp")
            .map_err(failed)?;
        let listener = UnixListener::bind(dir.path().join("start")).map_err(failed)?;
        launch
            .env
            .insert("BYOK_BOKI_RENDEZVOUS".into(), dir.path().as_os_str().into());
        if let Some(prior) = inspect(&self.launch).await.map_err(failed)? {
            let reason = "This attempt already has a managed terminal.";
            return Err(if prior.finished {
                failed(reason)
            } else {
                StillRunning(reason.into()).into()
            });
        }
        // The worker waits only so long for its terminal, and the start of another task can take
        // longer than that. So this waits for its turn before there is a worker.
        let mut stopped = cancelled.clone();
        let turn = tokio::select! {
            biased;
            _ = stopped.wait_for(|it| *it) => return Err(failed("The start was cancelled.")),
            turn = self.owner.turn() => turn,
        };
        let mut started = std::pin::pin!(self.inner.start_unless(launch, cancelled.clone()));
        let mut proxy = tokio::select! {
            incoming = timeout(Duration::from_secs(15), listener.accept()) => {
                incoming.map_err(failed)?.map_err(failed)?.0
            }
            premature = &mut started => {
                let session = premature?;
                session.control.close().await?;
                return Err(failed("The worker did not request a managed terminal."));
            }
        };
        let pid = proxy
            .peer_cred()
            .map_err(failed)?
            .pid()
            .ok_or_else(|| failed(IDENTITY))?;
        if *cancelled.borrow() {
            return Err(failed("The start was cancelled."));
        }
        let receipt = self.start_worker(dir.path(), pid, turn).await?;
        let child = receipt
            .pid
            .and_then(|p| i32::try_from(p).ok())
            .filter(|pid| *pid > 0)
            .ok_or_else(|| StillRunning(IDENTITY.into()))?;
        let opening = async {
            proxy.write_i32(child).await.map_err(failed)?;
            started.await
        }
        .await;
        match opening {
            Ok(session) => Ok(Session {
                events: session.events,
                control: Arc::new(ManagedControl {
                    launch: self.launch.clone(),
                    receipt,
                    inner: session.control,
                }),
            }),
            Err(error) => {
                drop(proxy);
                ended(&self.launch, &receipt).await?;
                Err(error)
            }
        }
    }
}

#[derive(Debug)]
struct ManagedControl {
    launch: Launch,
    receipt: Receipt,
    inner: Arc<dyn Control>,
}

#[async_trait]
impl Control for ManagedControl {
    fn session_ref(&self) -> SessionRef {
        self.inner.session_ref()
    }
    async fn prompt(&self, input: UserInput) -> Result<(), ControlError> {
        self.inner.prompt(input).await
    }
    async fn steer(&self, input: UserInput) -> Result<(), ControlError> {
        self.inner.steer(input).await
    }
    async fn interrupt(&self) -> Result<(), ControlError> {
        self.inner.interrupt().await
    }
    async fn close(&self) -> Result<(), StillRunning> {
        self.inner.close().await?;
        ended(&self.launch, &self.receipt).await
    }
}
