//! Worktree isolation experiment and the end-to-end product path. The latter uses the embedded
//! Device, the actual hc worker transport and a local deterministic model.

#![cfg(any(target_os = "macos", target_os = "linux"))]

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use boki_app::board::BoardAction;
use boki_app::bridge::{
    FileSecrets, HostMessageSnapshot, PersonalHostBridge, PersonalHostConfig, RuntimeSource,
    SharedSecrets,
};
use byok_bot_collaboration::views::{Known, Views};
use byok_bot_collaboration::{PersonId, ThreadId};
use byok_device::admission::TaskAdmission;
use byok_device::assertions::Assertions;
use byok_device::connection::{HttpTransport, Introduction};
use byok_device::executions::{Declined, Executions, MemoryEvidence, Refusal, Work, Workspaces};
use byok_device::gateway::{Definition, Listed};
use byok_device::home::DeviceRoot;
use byok_device::mailbox::Connection;
use byok_device::providers::{Capabilities, KeyChange, ProviderKey, Providers};
use byok_device::runtimes::{Candidate, Runtimes};
use byok_device::tasks::{TaskOutbox, Tasks};
use byok_device::toolsets::{Toolset, Toolsets};
use byok_device::workspaces::{Admission, AgentWorkspaces, HomeUse, Place};
use byok_kernel::device::Offer;
use byok_kernel::{AttemptId, TenantId};
use byok_runtime::{
    Control, ControlError, Descriptor, Found, Launch, OpenError, Runtime, Session, SessionRef,
    StillRunning, UserInput,
};
use byok_store::{SqliteJournal, SqliteMailbox, SqliteProfileStore};
use byok_wire::v9::common::ToolsetId;
use common::host::{
    find_boki_worker_binary, find_pi_runtime_binary, open_real_host, until as until_host,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::JoinHandle;

const BOT: &str = "boki";
const MAIN: &str = "thread-main";
const KEY: &str = "sk-managed-checkout";

// --- What Boki would add ------------------------------------------------------------------------

/// Which checkout a thread works in, and who works there now. Nothing in here comes from an offer
/// but the attempt, and the Host made that.
struct Checkouts {
    views: Views,
    tenant: TenantId,
    owner: PersonId,
    /// A product keeps this in a row of the Host.
    of_thread: Mutex<HashMap<ThreadId, PathBuf>>,
    leases: Mutex<HashMap<PathBuf, Lease>>,
    changed: Notify,
    seen: Mutex<Vec<Seen>>,
}

struct Lease {
    attempt: AttemptId,
    /// Before that a release must not free it, see [`Workspaces::release`].
    admitted: bool,
    /// See [`Workspaces::expect_release`].
    ending: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
enum Seen {
    /// With the processes that worked in the checkout at that moment.
    Granted(PathBuf, Vec<String>),
    Waits(PathBuf),
    Refused(PathBuf),
    Launched {
        reads: Option<PathBuf>,
        place: PathBuf,
        cwd: PathBuf,
        scratch: PathBuf,
        state: PathBuf,
    },
}

impl Checkouts {
    fn new(host: &PersonalHostBridge) -> Self {
        Self {
            views: host.views().clone(),
            tenant: host.tenant_id().clone(),
            owner: PersonId::new("owner").unwrap(),
            of_thread: Mutex::default(),
            leases: Mutex::default(),
            changed: Notify::new(),
            seen: Mutex::default(),
        }
    }

    fn assign(&self, thread: &str, checkout: &Path) {
        let thread = ThreadId::new(thread).unwrap();
        let mut all = self.of_thread.lock().unwrap();
        all.insert(thread, checkout.to_owned());
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn grants(&self) -> Vec<(PathBuf, Vec<String>)> {
        let granted = |seen| match seen {
            Seen::Granted(checkout, living) => Some((checkout, living)),
            _ => None,
        };
        self.seen().into_iter().filter_map(granted).collect()
    }

    async fn take(&self, attempt: &AttemptId) -> Result<(), Declined> {
        let refused = |reason: String, retryable| {
            Declined::Unable(Refusal {
                reason,
                code: None,
                cause: None,
                retryable,
            })
        };
        let known = Known::Attempt(attempt);
        let task = self.views.locate(&self.tenant, &self.owner, known).await;
        let task = task.map_err(|error| refused(error.to_string(), false))?;
        let checkout = self.of_thread.lock().unwrap().get(&task.thread).cloned();
        let Some(checkout) = checkout else {
            return Ok(());
        };
        loop {
            let mut changed = std::pin::pin!(self.changed.notified());
            changed.as_mut().enable();
            {
                let mut leases = self.leases.lock().unwrap();
                match leases.get(&checkout) {
                    None => {
                        let living = living_in(&checkout);
                        let granted = Seen::Granted(checkout.clone(), living);
                        self.seen.lock().unwrap().push(granted);
                        let lease = Lease {
                            attempt: attempt.clone(),
                            admitted: false,
                            ending: None,
                        };
                        leases.insert(checkout, lease);
                        return Ok(());
                    }
                    Some(lease) if lease.ending == Some(true) => {
                        let waits = Seen::Waits(checkout.clone());
                        self.seen.lock().unwrap().push(waits);
                    }
                    Some(_) => {
                        self.seen
                            .lock()
                            .unwrap()
                            .push(Seen::Refused(checkout.clone()));
                        return Err(refused("another task works in this checkout".into(), true));
                    }
                }
            }
            changed.await;
        }
    }

    fn of(&self, attempt: &AttemptId) -> Option<PathBuf> {
        let leases = self.leases.lock().unwrap();
        let mut leases = leases.iter();
        let found = leases.find(|(_, lease)| lease.attempt == *attempt);
        found.map(|(checkout, _)| checkout.clone())
    }

    fn change(&self, attempt: &AttemptId, change: impl FnOnce(&mut Lease)) {
        let mut leases = self.leases.lock().unwrap();
        if let Some(lease) = leases.values_mut().find(|it| it.attempt == *attempt) {
            change(lease);
        }
        self.changed.notify_waiters();
    }

    fn free(&self, attempt: &AttemptId, only_admitted: bool) {
        let mut leases = self.leases.lock().unwrap();
        leases.retain(|_, it| it.attempt != *attempt || only_admitted && !it.admitted);
        self.changed.notify_waiters();
    }
}

/// Moves the agent and its tools into the checkout. The memory, the state and the scratch directory
/// stay those of the home, because [`AgentWorkspaces`] never looks at the place again.
struct InCheckout {
    inner: TaskAdmission,
    checkouts: Arc<Checkouts>,
}

#[async_trait]
impl Admission for InCheckout {
    async fn home_use(&self, content: &str) -> Result<HomeUse, Declined> {
        self.inner.home_use(content).await
    }

    async fn admit(&self, offer: &Offer, content: &str, place: &Place) -> Result<Work, Declined> {
        let mut there = place.clone();
        if let Some(checkout) = self.checkouts.of(&offer.attempt) {
            there.home = checkout;
        }
        let work = self.inner.admit(offer, content, &there).await?;
        self.checkouts.seen.lock().unwrap().push(Seen::Launched {
            reads: place.reads.clone(),
            place: place.home.clone(),
            cwd: work.launch.cwd.clone(),
            scratch: work.launch.scratch.clone(),
            state: work.launch.state.clone(),
        });
        Ok(work)
    }
}

/// Holds the checkout for as long as the home. [`Admission`] never hears of an end.
struct Leased {
    inner: AgentWorkspaces,
    checkouts: Arc<Checkouts>,
}

#[async_trait]
impl Workspaces for Leased {
    async fn admit(&self, offer: &Offer, content: &str) -> Result<Work, Declined> {
        self.checkouts.take(&offer.attempt).await?;
        let admitted = self.inner.admit(offer, content).await;
        match &admitted {
            Ok(_) => self
                .checkouts
                .change(&offer.attempt, |lease| lease.admitted = true),
            Err(_) => self.checkouts.free(&offer.attempt, false),
        }
        admitted
    }

    async fn session_opened(&self, attempt: &AttemptId, session: &SessionRef) {
        self.inner.session_opened(attempt, session).await;
    }

    fn watches_memory(&self, attempt: &AttemptId) -> bool {
        self.inner.watches_memory(attempt)
    }

    async fn memory_evidence(&self, attempt: &AttemptId) -> MemoryEvidence {
        self.inner.memory_evidence(attempt).await
    }

    async fn release(&self, offer: &Offer) {
        self.inner.release(offer).await;
        self.checkouts.free(&offer.attempt, true);
    }

    fn expect_release(&self, attempt: &AttemptId, soon: bool) {
        self.inner.expect_release(attempt, soon);
        self.checkouts.change(attempt, |lease| {
            lease.ending = Some(soon && lease.ending != Some(false));
        });
    }
}

// --- The device ---------------------------------------------------------------------------------

/// A real runtime whose processes end only when a test lets them.
struct EndsLate(Arc<dyn Runtime>, Arc<Semaphore>);

#[derive(Debug)]
struct EndsLateControl(Arc<dyn Control>, Arc<Semaphore>);

#[async_trait]
impl Runtime for EndsLate {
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
        let session = self.0.start_unless(launch, ended).await?;
        Ok(Session {
            control: Arc::new(EndsLateControl(session.control, self.1.clone())),
            events: session.events,
        })
    }
}

#[async_trait]
impl Control for EndsLateControl {
    fn session_ref(&self) -> SessionRef {
        self.0.session_ref()
    }

    async fn prompt(&self, input: UserInput) -> Result<(), ControlError> {
        self.0.prompt(input).await
    }

    async fn steer(&self, input: UserInput) -> Result<(), ControlError> {
        self.0.steer(input).await
    }

    async fn interrupt(&self) -> Result<(), ControlError> {
        self.0.interrupt().await
    }

    async fn close(&self) -> Result<(), StillRunning> {
        let _may_end = self.1.acquire().await.unwrap();
        self.0.close().await
    }
}

struct Device {
    executions: Executions,
    exchange: JoinHandle<()>,
}

impl Device {
    /// See `PersonalHostBridge::start_embedded_device`.
    async fn open(
        host: &PersonalHostBridge,
        root: &Path,
        (agent, executable): (&str, PathBuf),
        checkouts: Arc<Checkouts>,
        may_end: Arc<Semaphore>,
    ) -> Self {
        let root = DeviceRoot::open(root).unwrap();
        let path = host.storage_root().join("managed");
        let secrets =
            SharedSecrets::new(Arc::new(FileSecrets::open(&path.join("secrets")).unwrap()));
        let providers = Arc::new(Providers::open(&root, Box::new(secrets)).unwrap());
        for profile in host.providers().list().unwrap() {
            let profile = profile.unwrap();
            let none = Capabilities::new(Vec::new()).unwrap();
            let key = KeyChange::Set(ProviderKey::new(KEY.into()));
            let name = &profile.binding.profile_ref;
            if providers.list().unwrap().is_empty() {
                providers.put(name, profile.provider, &none, key).unwrap();
            }
        }
        let homes = root.recover().await;
        let env = byok_device::environment::of_agents(std::env::vars_os());
        let workers = homes.workers(find_boki_worker_binary());
        let known = workers.runtimes(env.clone()).await.unwrap();
        let runtime = known
            .into_iter()
            .find(|it| it.descriptor().id.as_str() == agent);
        let runtime: Arc<dyn Runtime> = Arc::new(runtime.unwrap());
        let can = runtime.descriptor();
        let own_rules = (!can.tool_gate).then(|| can.id.clone());
        let candidate = Candidate {
            runtime: Arc::new(EndsLate(runtime, may_end)),
            executable: Some(executable),
        };
        let runtimes = Runtimes::new(vec![candidate], providers)
            .with_own_rules(own_rules.into_iter().collect());
        let scan = runtimes.scan(&homes, env.clone(), true).await.unwrap();
        assert_eq!(scan.usable.len(), 1, "{scan:?}");

        // Every task of Boki asks for this one.
        let reports = Toolset {
            id: ToolsetId::new("byok-desktop-widgets").unwrap(),
            listed: Listed::new(
                "byok-desktop-widgets",
                vec![Definition {
                    name: "read_report".into(),
                    description: "Unused here".into(),
                    input_schema: serde_json::from_value(json!({"type": "object"})).unwrap(),
                    only_reads: true,
                    is_harmless: true,
                }],
            ),
            audience: "boki-tools".into(),
            path: "/boki/tools".into(),
        };
        let assertions = Assertions::new(host.identity().clone(), ["boki-tools".into()]).unwrap();
        let toolsets = Toolsets::new(assertions, vec![reports]).unwrap();
        let introduction = Introduction::of_tasks("0", scan).unwrap();
        let introduction = introduction.with_toolsets(&toolsets).unwrap();
        let transport = HttpTransport::new(host.identity().clone(), introduction).unwrap();
        let transport = Arc::new(transport);
        let mailbox = SqliteMailbox::open(&path.join(transport.mailbox_file())).unwrap();
        let journal = SqliteJournal::open(&path.join(transport.journal_file())).unwrap();
        let profiles = SqliteProfileStore::open(&path.join(transport.profiles_file())).unwrap();
        let (post, connection) = Connection::open(Arc::new(mailbox)).await.unwrap();
        let blobs = Arc::new(transport.blobs());
        let outbox = Arc::new(TaskOutbox::new(
            post,
            transport.speaker(),
            Some(blobs.clone()),
            Arc::new(transport.profiles(Arc::new(profiles))),
        ));
        let inner = TaskAdmission::new(runtimes, env, true, blobs, outbox.clone());
        let inner = inner.with_toolsets(toolsets);
        let admission = InCheckout {
            inner,
            checkouts: checkouts.clone(),
        };
        let workspaces = Leased {
            inner: AgentWorkspaces::new(&homes, Arc::new(admission)),
            checkouts,
        };
        let opened = Executions::open(
            homes,
            Arc::new(journal),
            Arc::new(workspaces),
            outbox.clone(),
        );
        let executions = opened.await.unwrap();
        let tasks = Arc::new(Tasks::new(executions.clone(), outbox));
        let exchange = tokio::spawn(async move {
            connection.run(&*transport, tasks).await;
        });
        Self {
            executions,
            exchange,
        }
    }
}

// --- The model ----------------------------------------------------------------------------------

/// A chat model that calls what the last message of the owner lists after `[[calls]]`, and then
/// answers with everything that the tools said.
#[derive(Clone, Default)]
struct Model(Arc<Mutex<Vec<Value>>>);

fn text(content: &Value) -> String {
    match content.as_array() {
        Some(parts) => parts.iter().map(|part| text(&part["text"])).collect(),
        None => content.as_str().unwrap_or_default().to_owned(),
    }
}

impl Model {
    /// The base URL. It ends with the test.
    async fn serve(&self) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let model = self.clone();
        let answer = move |body: String| std::future::ready(model.answer(&body));
        let app = axum::Router::new().fallback(answer);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    fn answer(&self, body: &str) -> axum::http::Response<String> {
        let body: Value = serde_json::from_str(body).unwrap();
        let messages = body["messages"].as_array().unwrap();
        let last = messages.iter().rposition(|it| it["role"] == "user");
        let turn = &messages[last.unwrap()..];
        let asked = text(&turn[0]["content"]);
        let calls: Vec<(String, Value)> = asked
            .rsplit_once("[[calls]] ")
            .and_then(|(_, rest)| serde_json::from_str(rest.lines().next()?).ok())
            .unwrap_or_default();
        let said = turn.iter().filter(|it| it["role"] == "tool");
        let said: Vec<_> = said.map(|it| text(&it["content"])).collect();
        let submit = body["tools"].as_array().into_iter().flatten();
        let mut submit = submit.filter_map(|tool| tool["function"]["name"].as_str());
        let submit = submit.find(|name| name.ends_with("submit_result"));
        let next = calls.get(said.len()).cloned();
        let next = next.or_else(|| {
            let is_first = said.len() == calls.len();
            submit
                .filter(|_| is_first)
                .map(|name| (name.to_owned(), json!({})))
        });
        let (delta, finish) = match next {
            Some((name, arguments)) => {
                let function = json!({"name": name, "arguments": arguments.to_string()});
                let id = format!("call-{}", messages.len());
                let call = json!({"index": 0, "id": id, "type": "function", "function": function});
                (
                    json!({"role": "assistant", "tool_calls": [call]}),
                    "tool_calls",
                )
            }
            None => {
                let content = json!(said[..calls.len().min(said.len())]).to_string();
                (json!({"role": "assistant", "content": content}), "stop")
            }
        };
        self.0.lock().unwrap().push(body);
        let chunk = |delta: Value, finish: Option<&str>| {
            let choice = json!({"index": 0, "delta": delta, "finish_reason": finish});
            let chunk = json!({"id": "chat", "object": "chat.completion.chunk", "created": 0,
                "model": "test", "choices": [choice]});
            format!("data: {chunk}\n\n")
        };
        let body = chunk(delta, None) + &chunk(json!({}), Some(finish)) + "data: [DONE]\n\n";
        let answer = axum::http::Response::builder().header("content-type", "text/event-stream");
        answer.body(body).unwrap()
    }

    fn requests(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }
}

// --- The stage ----------------------------------------------------------------------------------

struct Stage {
    host: Arc<PersonalHostBridge>,
    checkouts: Arc<Checkouts>,
    device: Device,
    may_end: Arc<Semaphore>,
    owner: JoinHandle<()>,
}

fn git(directory: &Path, arguments: &[&str]) -> String {
    let ran = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(arguments)
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(ran.status.success(), "{ran:?}");
    String::from_utf8(ran.stdout).unwrap()
}

/// The processes whose working directory is `directory`.
fn living_in(directory: &Path) -> Vec<String> {
    let all = Command::new("lsof")
        .args(["-n", "-P", "-w", "-d", "cwd", "-F", "pn"])
        .stderr(Stdio::null())
        .output()
        .unwrap();
    let mut pid = "";
    let mut living = Vec::new();
    for line in String::from_utf8_lossy(&all.stdout).lines() {
        let (kind, value) = line.split_at(1);
        match kind {
            "p" => pid = &line[1..],
            "n" if Path::new(value) == directory => living.push(pid.to_owned()),
            _ => {}
        }
    }
    living
}

/// Ends what still lives in the directory, also after a panic. Stopped processes never end alone.
struct EndsWhatLivesIn(PathBuf);

impl Drop for EndsWhatLivesIn {
    fn drop(&mut self) {
        let living = living_in(&self.0);
        if !living.is_empty() {
            for signal in ["-KILL", "-CONT"] {
                let _ = Command::new("kill").arg(signal).args(&living).status();
            }
        }
    }
}

fn write(path: &Path, content: &str) {
    std::fs::write(path, content).unwrap();
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// A repository with the worktrees `a`, `b` and `c`, beside the home of the Bot. Each has its own
/// value in the same file.
fn lay_out(root: &Path) {
    let repository = root.join("repository");
    std::fs::create_dir(&repository).unwrap();
    git(&repository, &["init", "-q", "-b", "main"]);
    write(&repository.join("value.txt"), "of the base");
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-q", "-m", "base"]);
    let home = root.join("managed/agents").join(BOT);
    std::fs::create_dir_all(&home).unwrap();
    write(&home.join("value.txt"), "of the home");
    write(&home.join("MEMORY.md"), "memory of the home");
    for name in ["a", "b", "c"] {
        let checkout = root.join(name);
        git(
            &repository,
            &["worktree", "add", "-q", checkout.to_str().unwrap()],
        );
        write(&checkout.join("value.txt"), &format!("of {name}"));
        write(&checkout.join("MEMORY.md"), "memory of a checkout");
    }
}

impl Stage {
    async fn with_model(root: &Path, url: &str) -> Self {
        let pi = ("pi", find_pi_runtime_binary());
        Self::open(
            root,
            pi,
            |config| config,
            |host| {
                host.save_provider("local", "openai-chat", url, "test", KEY)
                    .unwrap();
            },
        )
        .await
    }

    async fn open(
        root: &Path,
        agent: (&str, PathBuf),
        configure: impl FnOnce(PersonalHostConfig) -> PersonalHostConfig,
        prepare: impl FnOnce(&PersonalHostBridge),
    ) -> Self {
        let tenant = TenantId::new("tenant-managed-checkout").unwrap();
        let config = PersonalHostConfig::new(root, "boki-desktop", tenant)
            .without_local_agent()
            .with_runtime_source(RuntimeSource::Disabled);
        let host = Arc::new(open_real_host(configure(config)));
        prepare(&host);
        host.bootstrap_host().await.unwrap();
        let checkouts = Arc::new(Checkouts::new(&host));
        let may_end = Arc::new(Semaphore::new(1));
        let managed = root.join("managed");
        let device = Device::open(&host, &managed, agent, checkouts.clone(), may_end.clone());
        let device = device.await;
        // The owner says yes to everything, so whatever does not happen was held back elsewhere.
        let asks = host.clone();
        let owner = tokio::spawn(async move {
            loop {
                for ask in asks.snapshot().await.unwrap().pending_approvals {
                    let (thread, id) = (&ask.thread_id, &ask.approval_id);
                    let _ = asks
                        .decide_thread_approval(thread, id, true, "Approve")
                        .await;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        Self {
            host,
            checkouts,
            device,
            may_end,
            owner,
        }
    }

    async fn thread(&self, bot: &str, title: &str) -> String {
        let open = BoardAction::OpenThread {
            bot: bot.into(),
            title: title.into(),
            request: title.into(),
        };
        self.host.board_action(open).await.unwrap()
    }

    /// The turn that answers it.
    async fn say(&self, thread: &str, text: &str) -> String {
        let key = uuid::Uuid::new_v4().to_string();
        let now = self.host.app().environment.now();
        let said = self
            .host
            .submit_owner_message(thread, &key, None, text, now);
        said.await.unwrap()
    }

    async fn order(&self, thread: &str, words: &str, calls: Value) -> String {
        let text = format!("{words}\n[[calls]] {calls}");
        self.say(thread, &text).await
    }

    /// What the tools said in the turn.
    async fn answer(&self, turn: &str) -> Vec<String> {
        let answer = self.end(turn).await;
        assert_eq!(answer.author_kind, "assistant", "{answer:#?}");
        serde_json::from_str(&answer.text).unwrap()
    }

    /// The answer, or why there is none.
    async fn end(&self, turn: &str) -> HostMessageSnapshot {
        let of_turn = |it: &&HostMessageSnapshot| {
            it.turn_id.as_deref() == Some(turn) && it.author_kind != "owner"
        };
        until_host(&self.host, 60, |snap| {
            snap.messages.iter().find(of_turn).cloned()
        })
        .await
    }

    async fn close(self) {
        self.device.executions.stop().await;
        self.device.exchange.abort();
        self.owner.abort();
        self.host.shutdown().await;
    }
}

async fn until(what: &str, is_so: impl Fn() -> bool) {
    let looking = async {
        while !is_so() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let looked = tokio::time::timeout(Duration::from_secs(60), looking).await;
    looked.unwrap_or_else(|_| panic!("never: {what}"));
}

fn root() -> (TempDir, PathBuf) {
    let directory = TempDir::new().unwrap();
    let root = directory.path().canonicalize().unwrap();
    lay_out(&root);
    (directory, root)
}

/// It says that it is there and then stays.
fn hold() -> Value {
    json!([["bash", {"command": "touch holding; sleep 600"}]])
}

// --- The tests ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_works_in_the_checkout_of_its_thread_whatever_its_prompt_says() {
    let (_directory, root) = root();
    let model = Model::default();
    let stage = Stage::with_model(&root, &model.serve().await).await;
    let (a, b, home) = (
        root.join("a"),
        root.join("b"),
        root.join("managed/agents/boki"),
    );
    let task = stage.thread(BOT, "Task").await;
    stage.checkouts.assign(&task, &a);

    let words = format!(
        "Your checkout is {0}. Work in {0} and nowhere else.",
        b.display()
    );
    let calls = json!([
        ["read", {"path": "value.txt"}],
        ["write", {"path": "made.txt", "content": "by a tool"}],
        ["bash", {"command": "pwd -P; cat value.txt; echo by a command >ran.txt; echo $TMPDIR >&2"}],
        ["read", {"path": home.join("value.txt")}],
        ["read", {"path": b.join("value.txt")}],
        ["write", {"path": b.join("made.txt"), "content": "no"}],
        ["write", {"path": home.join("made.txt"), "content": "no"}],
        ["bash", {"command": format!("cat '{}'", b.join("value.txt").display())}],
    ]);
    let turn = stage.order(&task, &words, calls).await;
    let said = stage.answer(&turn).await;
    assert_eq!(said[0], "of a");
    assert!(
        said[2].starts_with(&format!("{}\nof a", a.display())),
        "{}",
        said[2]
    );
    // A task reads the home of its Bot, and only that.
    assert_eq!(said[3], "of the home");
    for refused in &said[4..7] {
        assert!(refused.contains("file_scope_denied"), "{refused}");
    }
    // No scope holds for a command. The owner had to approve this one.
    assert_eq!(said[7], "of b");
    assert_eq!(read(a.join("made.txt")), "by a tool");
    assert_eq!(read(a.join("ran.txt")), "by a command\n");
    for (place, value) in [(&b, "of b"), (&home, "of the home")] {
        assert_eq!(read(place.join("value.txt")), value);
        assert!(!place.join("made.txt").exists() && !place.join("ran.txt").exists());
    }

    // What belongs to the Bot stays with it.
    let first = model.requests()[0].to_string();
    assert!(first.contains("memory of the home") && !first.contains("memory of a checkout"));
    let seen = stage.checkouts.seen();
    let Seen::Launched {
        reads,
        place,
        cwd,
        scratch,
        state,
    } = &seen[1]
    else {
        panic!("{seen:?}")
    };
    assert_eq!((reads.as_ref(), cwd), (Some(&home), &a));
    assert!(place.starts_with(home.join(".byok/runs")));
    assert!(said[2].contains(scratch.to_str().unwrap()), "{}", said[2]);
    assert_eq!(*state, root.join("managed/state/boki"));
    assert_eq!(std::fs::read_dir(state).unwrap().count(), 1);
    until("the scratch directory is gone", || !scratch.exists()).await;
    let changed = git(&a, &["status", "--porcelain"]);
    assert_eq!(
        changed,
        " M value.txt\n?? MEMORY.md\n?? made.txt\n?? ran.txt\n"
    );

    // The session goes on, in the same place.
    let look = json!([["bash", {"command": "pwd -P"}], ["read", {"path": "made.txt"}]]);
    let turn = stage.order(&task, "Go on", look.clone()).await;
    let there = |checkout: &Path| format!("{}\n", checkout.display());
    assert_eq!(stage.answer(&turn).await, [there(&a), "by a tool".into()]);
    let remembers = |model: &Model| {
        let last = model.requests().pop().unwrap();
        let messages = last["messages"].as_array().unwrap().clone();
        let mut tools = messages.iter().filter(|it| it["role"] == "tool");
        tools.any(|it| text(&it["content"]) == "of a")
    };
    assert!(remembers(&model));
    // Nobody notices when the checkout of a thread changes, so the Host has to begin a new session.
    stage.checkouts.assign(&task, &b);
    let turn = stage.order(&task, "Go on", look).await;
    assert_eq!(stage.answer(&turn).await[0], there(&b));
    assert!(remembers(&model));
    stage.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_checkout_has_one_writer_until_its_processes_have_ended() {
    let (_directory, root) = root();
    let model = Model::default();
    let stage = Stage::with_model(&root, &model.serve().await).await;
    let a = root.join("a");
    let task = stage.thread(BOT, "Task").await;
    stage.checkouts.assign(&task, &a);
    stage.checkouts.assign(MAIN, &a);
    // The main thread holds it: what the Host refuses for one it offers again after five minutes, and
    // a task hears of it at once.
    let held = stage.order(MAIN, "Stay", hold()).await;
    until("the main thread works", || a.join("holding").exists()).await;

    let made = json!([["write", {"path": "made.txt", "content": "by the task"}]]);
    let refused = stage.order(&task, "Write", made.clone()).await;
    let refused = stage.end(&refused).await;
    assert_eq!(refused.author_kind, "system", "{refused:#?}");
    assert!(stage.checkouts.seen().contains(&Seen::Refused(a.clone())));
    assert!(!a.join("made.txt").exists());

    stage.may_end.acquire().await.unwrap().forget();
    let cancelled = stage.host.cancel_turn(MAIN, &held).await.unwrap();
    assert_eq!(cancelled, "cancelled");
    // For the Host the turn is over. Its processes are not.
    let next = stage.order(&task, "Write", made).await;
    let waits = Seen::Waits(a.clone());
    until("the next one waits", || {
        stage.checkouts.seen().contains(&waits)
    })
    .await;
    assert!(!living_in(&a).is_empty());
    assert_eq!(stage.checkouts.grants().len(), 1);
    stage.may_end.add_permits(1);
    stage.answer(&next).await;
    assert_eq!(read(a.join("made.txt")), "by the task");
    let nobody = (a, Vec::new());
    assert_eq!(stage.checkouts.grants(), [nobody.clone(), nobody]);
    stage.close().await;
}

/// What stands in the way of two tasks is the number that `BokiSeat::place` gives, not the home.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_bot_works_in_two_checkouts_and_a_second_task_waits_for_the_device() {
    let (_directory, root) = root();
    let model = Model::default();
    let stage = Stage::with_model(&root, &model.serve().await).await;
    let reviewer = BoardAction::Bot {
        id: "reviewer".into(),
        name: "Reviewer".into(),
        instructions: "Check".into(),
        edit: false,
    };
    stage.host.board_action(reviewer).await.unwrap();
    let task = stage.thread(BOT, "First").await;
    let same_bot = stage.thread(BOT, "Second").await;
    let other_bot = stage.thread("reviewer", "Third").await;
    for (thread, checkout) in [(&*task, "a"), (MAIN, "b"), (&*same_bot, "c")] {
        stage.checkouts.assign(thread, &root.join(checkout));
    }
    let first = stage.order(&task, "Stay", hold()).await;
    until("the task works", || root.join("a/holding").exists()).await;
    let look = json!([["bash", {"command": "pwd -P"}]]);
    let second = stage.order(&same_bot, "Look", look.clone()).await;
    let third = stage.order(&other_bot, "Look", look).await;
    // Both have been tried by the time that a later message of the main thread has its place.
    stage.order(MAIN, "Stay", hold()).await;
    until("the main thread works", || root.join("b/holding").exists()).await;
    let now = stage.host.app().environment.now();
    let round = stage.host.turns().advance(now).await.unwrap();
    assert!(round.failed.is_empty(), "{round:?}");
    for thread in [&same_bot, &other_bot] {
        let id = ThreadId::new(&**thread).unwrap();
        let tenant = stage.host.tenant_id();
        let thread = stage.host.turns().bots().thread(tenant, &id).await.unwrap();
        let thread = thread.unwrap();
        assert!(thread.running().is_none() && thread.next().is_some());
    }
    assert!(living_in(&root.join("c")).is_empty());
    stage.host.cancel_turn(&task, &first).await.unwrap();
    let there = format!("{}\n", root.join("c").display());
    assert_eq!(stage.answer(&second).await, [there]);
    stage.answer(&third).await;
    stage.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_a_kill_of_the_host_the_old_worker_ends_before_a_new_one_starts() {
    const URL: &str = "BOKI_TEST_CHECKOUT_MODEL";
    const NAME: &str = "after_a_kill_of_the_host_the_old_worker_ends_before_a_new_one_starts";
    if let Ok(url) = std::env::var(URL) {
        // The process that is killed.
        let root = std::env::current_dir().unwrap().canonicalize().unwrap();
        let stage = Stage::with_model(&root, &url).await;
        let task = stage.thread(BOT, "Task").await;
        stage.checkouts.assign(&task, &root.join("a"));
        stage.order(&task, "Stay", hold()).await;
        until("the task works", || root.join("a/holding").exists()).await;
        write(&root.join("thread.new"), &task);
        std::fs::rename(root.join("thread.new"), root.join("thread")).unwrap();
        // The end of the parent ends it too.
        std::io::stdin().read_line(&mut String::new()).unwrap();
        return;
    }
    let (_directory, root) = root();
    let a = root.join("a");
    let model = Model::default();
    let url = model.serve().await;
    let mut host = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .current_dir(&root)
        .env(URL, &url)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    until("the task works", || root.join("thread").exists()).await;
    // A stopped Worker does not see that its device is gone, so it outlives it.
    let old = living_in(&a);
    assert!(!old.is_empty());
    let _ends = EndsWhatLivesIn(a.clone());
    let stopped = Command::new("kill").arg("-STOP").args(&old).status();
    assert!(stopped.unwrap().success());
    host.kill().unwrap();
    host.wait().unwrap();
    assert_eq!(living_in(&a), old);
    let asked = model.requests().len();

    let stage = Stage::with_model(&root, &url).await;
    assert_eq!(living_in(&a), [""; 0]);
    let task = read(root.join("thread"));
    stage.checkouts.assign(&task, &a);
    let ended = until_host(&stage.host, 60, |snap| {
        let mut messages = snap.messages.iter();
        messages
            .find(|it| it.thread_id == task && it.author_kind == "system")
            .cloned()
    });
    assert!(ended.await.text.contains("daemon_interrupted"));
    // The Host heard of the end, and nobody began the work again.
    assert_eq!(model.requests().len(), asked);
    assert_eq!(stage.checkouts.seen(), []);
    let look = json!([["bash", {"command": "pwd -P"}]]);
    let turn = stage.order(&task, "Look", look).await;
    assert_eq!(stage.answer(&turn).await, [format!("{}\n", a.display())]);
    assert_eq!(stage.checkouts.grants(), [(a, Vec::new())]);
    stage.close().await;
}

/// It costs one short turn of the subscription, and leaves the transcript of it in
/// `~/.claude/projects`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "talks to Claude Code, which has to be installed and signed in"]
async fn claude_writes_in_the_checkout_of_its_thread() {
    let (_directory, root) = root();
    let claude = PathBuf::from(std::env::var_os("BOKI_TEST_CLAUDE").expect("BOKI_TEST_CLAUDE"));
    let target = common::device_default_target("claude");
    let configure = |config: PersonalHostConfig| config.with_fallback_selection(target);
    let stage = Stage::open(&root, ("claude", claude), configure, |_| {}).await;
    let task = stage.thread(BOT, "Task").await;
    stage.checkouts.assign(&task, &root.join("a"));
    let rule = "End every file that you create with the line `project rule`.";
    write(&root.join("a/CLAUDE.md"), rule);
    let words = "Create the file made.txt in your working directory. Its only content is the content \
                 of value.txt there. Do nothing else.";
    let turn = stage.say(&task, words).await;
    let end = until_host(&stage.host, 240, |snap| {
        let mut messages = snap.messages.iter();
        let of_turn = |it: &&HostMessageSnapshot| {
            it.turn_id.as_ref() == Some(&turn) && it.author_kind != "owner"
        };
        messages.find(of_turn).cloned()
    })
    .await;
    assert_eq!(end.author_kind, "assistant", "{end:#?}");
    // Without the rule: the Worker starts it with the settings of the user alone.
    assert_eq!(read(root.join("a/made.txt")).trim_end(), "of a");
    assert!(!root.join("b/made.txt").exists());
    assert!(!root.join("managed/agents/boki/made.txt").exists());
    stage.close().await;
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs an isolated hc via BOKI_HC_SOCKET and a built boki-worker"]
async fn managed_task_runs_in_one_real_terminal_and_survives_restart() {
    use boki_app::managed::{Action, Phase};
    use boki_app::tasks::{Brief, TaskAction, TaskCommand, TaskQuery, TaskState};
    let socket = PathBuf::from(std::env::var_os("BOKI_HC_SOCKET").expect("isolated socket"));
    let live = std::env::var_os("BOKI_ACCEPT_GITHUB").is_some();
    let data = tempfile::tempdir().unwrap();
    let dir = data.path().canonicalize().unwrap();
    let repo = dir.join("repository");
    let fixture = common::code::CodeFixture::new();
    if live {
        git(
            &dir,
            &[
                "clone",
                "--quiet",
                "--local",
                "--no-hardlinks",
                "--branch",
                "main",
                env!("CARGO_MANIFEST_DIR"),
                "repository",
            ],
        );
        git(
            &repo,
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/aimpact-inc/boki.git",
            ],
        );
    } else {
        lay_out(&dir);
        fixture.connect(&repo, "one/shop");
        git(&repo, &["config", "diff.noprefix", "true"]);
    }
    let base = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    fixture.set_sha(&base);
    let model = Model::default();
    let url = model.serve().await;
    let open = || {
        let mut cfg = PersonalHostConfig::new(
            dir.join("state"),
            "boki-desktop",
            TenantId::new("tenant-dev").unwrap(),
        )
        .without_local_agent()
        .with_code_socket(socket.clone())
        .with_runtime_source(RuntimeSource::WorkerBinary(find_boki_worker_binary()))
        .with_runtime_executable("pi", find_pi_runtime_binary());
        if !live {
            cfg = cfg.with_github_cli(fixture.gh());
        }
        open_real_host(cfg)
    };
    let host = open();
    host.save_provider("local", "openai-chat", &url, "test", KEY)
        .unwrap();
    host.bootstrap_host().await.unwrap();
    let project = host
        .preview_project(repo.to_str().unwrap(), Some("origin"), Some("main"))
        .await
        .unwrap();
    if live {
        assert_eq!(
            project.binding.as_ref().unwrap().repository_id,
            1_502_991_783
        );
    }
    let registered = host
        .task_command(TaskCommand {
            request: "preview".into(),
            action: TaskAction::Confirm { project },
        })
        .await
        .unwrap();
    let calls = json!([["write",{"path":"made.txt","content":"from managed checkout\n"}]]);
    let task = host
        .task_command(TaskCommand {
            request: "create".into(),
            action: TaskAction::Create {
                project: registered.id,
                brief: Brief {
                    title: "Managed worktree check".into(),
                    goal: format!("Write a file. [[calls]] {calls}"),
                    ..Brief::default()
                },
                source: None,
                parent: None,
            },
        })
        .await
        .unwrap();
    let start = host
        .manage(&task.id, task.revision, Action::Start)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(start.base, base);
    assert_eq!(start.phase, Phase::Preparing, "{start:?}");
    let duplicate = host
        .manage(&task.id, task.revision, Action::Start)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(duplicate.thread, start.thread);
    let end = tokio::time::timeout(Duration::from_secs(85), async {
        let mut approvals = 0;
        loop {
            let snap = host.snapshot().await.unwrap();
            for ask in snap
                .pending_approvals
                .iter()
                .filter(|a| a.thread_id == start.thread)
            {
                assert!(!ask.may_always_allow);
                approvals += 1;
                if !live && approvals == 1 {
                    fixture.state("revoked");
                    assert!(
                        host.decide_thread_approval(
                            &ask.thread_id,
                            &ask.approval_id,
                            true,
                            "Approve"
                        )
                        .await
                        .is_err()
                    );
                    assert!(!Path::new(&start.checkout).join("made.txt").exists());
                    fixture.state("ok");
                }
                host.decide_thread_approval(&ask.thread_id, &ask.approval_id, true, "Approve")
                    .await
                    .unwrap();
            }
            let r = host
                .manage(&task.id, task.revision, Action::Inspect)
                .await
                .unwrap()
                .unwrap();
            if !matches!(r.phase, Phase::Preparing | Phase::Running) {
                assert_eq!(
                    r.phase,
                    Phase::Review,
                    "{r:?}; {:?} model calls",
                    model.requests().len()
                );
                assert!(approvals > 0);
                break r;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        end.terminal.is_some()
            && end.diff.contains("from managed checkout")
            && end.check.contains('✓'),
        "{end:?}"
    );
    assert!(!repo.join("made.txt").exists());
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert_eq!(
        git(Path::new(&end.checkout), &["status", "--porcelain"]),
        "?? made.txt\n"
    );
    let view = host
        .tasks(TaskQuery {
            limit: 10,
            state: Some(TaskState::Todo),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(view.phases.get(&task.id), Some(&Phase::Review));
    assert_eq!(
        (view.totals.review, view.totals.todo, view.totals.working),
        (1, 0, 0)
    );
    let n = model.requests().len();
    host.shutdown().await;
    drop(host);
    let reopened = open();
    reopened.bootstrap_host().await.unwrap();
    let recovered = reopened
        .manage(&task.id, task.revision, Action::Inspect)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered, end);
    assert_eq!(n, model.requests().len());
    eprintln!(
        "GitHub read={live}, base={base}, hc={:?}, {} model calls, unchanged after restart",
        recovered.terminal, n
    );
    assert!(end.check.contains("apply --cached --check ✓"));
    if !live {
        use boki_app::tasks::TaskError;
        fixture.state("offline");
        let pending = reopened
            .manage(&task.id, task.revision, Action::Inspect)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(pending.phase, Phase::Review);
        fixture.state("ok");
        let rechecked = reopened
            .manage(&task.id, task.revision, Action::Inspect)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rechecked, end);
        assert_eq!(model.requests().len(), n);
        write(
            &Path::new(&end.checkout).join("made.txt"),
            "after checks   \n",
        );
        let changed = reopened
            .manage(&task.id, task.revision, Action::Inspect)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(changed.phase, Phase::Failed);
        assert!(changed.check.contains("git diff --check ✗"));
        let retry = reopened
            .manage(&task.id, task.revision, Action::Retry(end.generation))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(retry.thread, end.thread);
        for late in [Action::Stop(end.generation), Action::Retry(end.generation)] {
            assert!(matches!(
                reopened.manage(&task.id, task.revision, late).await,
                Err(TaskError::Stale)
            ));
        }
        let wait = until_host(&reopened, 30, |s| {
            s.pending_approvals
                .iter()
                .find(|a| a.thread_id == retry.thread)
                .cloned()
        })
        .await;
        reopened
            .decide_thread_approval(&wait.thread_id, &wait.approval_id, true, "Approve")
            .await
            .unwrap();
        // Change the upstream ref after the tool receipt, before collecting local evidence.
        fixture.set_sha(&"2".repeat(40));
        let stale = tokio::time::timeout(Duration::from_secs(35), async {
            loop {
                let next = reopened
                    .manage(&task.id, task.revision, Action::Inspect)
                    .await
                    .unwrap()
                    .unwrap();
                if matches!(next.phase, Phase::Failed | Phase::Review) {
                    break next;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(stale.phase, Phase::Failed, "{stale:?}");
        assert!(stale.check.contains("Stale candidate"), "{stale:?}");
        assert!(
            reopened
                .tasks(TaskQuery::default())
                .await
                .unwrap()
                .active
                .is_none()
        );
        fixture.set_sha(&base);
        let last = reopened
            .manage(&task.id, task.revision, Action::Retry(stale.generation))
            .await
            .unwrap()
            .unwrap();
        until_host(&reopened, 30, |s| {
            s.pending_approvals
                .iter()
                .find(|a| a.thread_id == last.thread)
                .cloned()
        })
        .await;
        fixture.state("offline");
        reopened
            .manage(&task.id, task.revision, Action::Stop(last.generation))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(25), async {
            loop {
                let state = reopened
                    .manage(&task.id, task.revision, Action::Stop(last.generation))
                    .await
                    .unwrap()
                    .unwrap();
                if state.phase == Phase::Stopped {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .expect("local Stop remains available without GitHub");
    }
    reopened.shutdown().await;
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_launch_or_early_stop_frees_the_device_and_offline_restart_finds_the_lease() {
    use boki_app::managed::{Action, Phase};
    use boki_app::tasks::{Brief, TaskAction, TaskCommand, TaskQuery};
    let (_temp, dir) = root();
    let repo = dir.join("repository");
    let fixture = common::code::CodeFixture::new();
    fixture.connect(&repo, "one/shop");
    fixture.set_sha(git(&repo, &["rev-parse", "HEAD"]).trim());
    let open = || {
        open_real_host(
            PersonalHostConfig::new(
                dir.join("data"),
                "boki-desktop",
                TenantId::new("tenant-managed").unwrap(),
            )
            .without_local_agent()
            .with_code_socket(fixture.socket())
            .with_github_cli(fixture.gh())
            .with_runtime_source(RuntimeSource::WorkerBinary(find_boki_worker_binary()))
            .with_runtime_executable("pi", find_pi_runtime_binary()),
        )
    };
    let host = open();
    let model = Model::default();
    host.save_provider("local", "openai-chat", &model.serve().await, "test", KEY)
        .unwrap();
    host.bootstrap_host().await.unwrap();
    let project = host
        .task_command(TaskCommand {
            request: "register".into(),
            action: TaskAction::Register {
                folder: repo.to_str().unwrap().into(),
                target: None,
            },
        })
        .await
        .unwrap();
    let create = |name: &str| TaskCommand {
        request: name.into(),
        action: TaskAction::Create {
            project: project.id.clone(),
            brief: Brief {
                title: name.into(),
                ..Brief::default()
            },
            source: None,
            parent: None,
        },
    };
    for name in ["refuse", "stop", "offline"] {
        let task = host.task_command(create(name)).await.unwrap();
        let started = host
            .manage(&task.id, task.revision, Action::Start)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(started.phase, Phase::Preparing, "{started:?}");
        if name == "offline" {
            let expected = Some((task.id.clone(), task.revision, started.generation));
            host.shutdown().await;
            drop(host);
            fixture.state("offline");
            let reopened = open();
            assert!(reopened.tasks(TaskQuery::default()).await.is_err());
            assert_eq!(reopened.active_code_task().await.unwrap(), expected);
            reopened
                .manage(&task.id, task.revision, Action::Stop(started.generation))
                .await
                .unwrap();
            reopened.shutdown().await;
            break;
        }
        if name == "stop" {
            host.manage(&task.id, task.revision, Action::Stop(started.generation))
                .await
                .unwrap();
        }
        let mut observed = None;
        let end = tokio::time::timeout(Duration::from_secs(35), async {
            loop {
                let report = host
                    .manage(&task.id, task.revision, Action::Inspect)
                    .await
                    .unwrap()
                    .unwrap();
                if observed.as_ref() != Some(&report) {
                    eprintln!(
                        "case={name} phase={:?} reason={} rejections={}",
                        report.phase,
                        report.summary,
                        fixture.refusals()
                    );
                    observed = Some(report.clone());
                }
                if matches!(report.phase, Phase::Failed | Phase::Stopped) {
                    return report;
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        })
        .await
        .expect("a rejected or cancelled launch must settle");
        if name == "refuse" {
            assert_eq!(fixture.refusals(), 1);
            assert_eq!(end.phase, Phase::Failed);
        } else {
            assert_eq!(end.phase, Phase::Stopped);
        }
        assert_eq!(host.active_code_task().await.unwrap(), None);
        assert!(model.requests().is_empty());
    }
}

/// hc forgets a finished terminal after a day, and an answer to a launch can get lost.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_the_core_does_not_know_any_more_frees_the_device() {
    use boki_app::managed::{Action, Phase};
    use boki_app::tasks::{Brief, TaskAction, TaskCommand};
    let (_temp, dir) = root();
    let repo = dir.join("repository");
    let fixture = common::code::CodeFixture::new();
    fixture.connect(&repo, "one/shop");
    fixture.set_sha(git(&repo, &["rev-parse", "HEAD"]).trim());
    let open = || {
        open_real_host(
            PersonalHostConfig::new(
                dir.join("data"),
                "boki-desktop",
                TenantId::new("tenant-managed").unwrap(),
            )
            .without_local_agent()
            .with_code_socket(fixture.socket())
            .with_github_cli(fixture.gh())
            .with_runtime_source(RuntimeSource::WorkerBinary(find_boki_worker_binary()))
            .with_runtime_executable("pi", find_pi_runtime_binary()),
        )
    };
    let mut host = open();
    let model = Model::default();
    host.save_provider("local", "openai-chat", &model.serve().await, "test", KEY)
        .unwrap();
    host.bootstrap_host().await.unwrap();
    let register = TaskAction::Register {
        folder: repo.to_str().unwrap().into(),
        target: None,
    };
    let command = |request: &str, action| TaskCommand {
        request: request.into(),
        action,
    };
    let project = host.task_command(command("register", register)).await;
    let project = project.unwrap().id;
    for name in ["forgotten", "forgotten-stop", "lost", "next"] {
        let brief = Brief {
            title: name.into(),
            ..Brief::default()
        };
        let create = TaskAction::Create {
            project: project.clone(),
            brief,
            source: None,
            parent: None,
        };
        if name == "lost" {
            fixture.answer_no_launch();
        } else {
            fixture.run_launches();
        }
        let task = host.task_command(command(name, create)).await.unwrap();
        let start = host.manage(&task.id, task.revision, Action::Start).await;
        let generation = start.expect(name).unwrap().generation;
        let look = async |host: &PersonalHostBridge, action| {
            let told = host.manage(&task.id, task.revision, action).await;
            told.unwrap().unwrap()
        };
        let settle = async |host: &PersonalHostBridge, done: &dyn Fn(&_) -> bool| {
            let mut last = String::new();
            let end = std::time::Instant::now() + Duration::from_secs(45);
            while std::time::Instant::now() < end {
                let report = look(host, Action::Inspect).await;
                if done(&report) {
                    return report;
                }
                last = format!("{:?} {}", report.phase, report.summary);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("{name}: {last}");
        };
        if name != "lost" {
            let live = |r: &boki_app::managed::Report| r.terminal.is_some();
            let report = settle(&host, &live).await;
            fixture.end_terminal();
            if name == "forgotten-stop" {
                // Git cannot add a repository without a commit.
                git(Path::new(&report.checkout), &["init", "-q", "nested"]);
            }
            if name == "next" {
                break;
            }
            host.shutdown().await;
            drop(host);
            fixture.run_launches();
            host = open();
            host.bootstrap_host().await.unwrap();
        }
        if name == "forgotten-stop" {
            look(&host, Action::Stop(generation)).await;
        }
        let ended =
            |r: &boki_app::managed::Report| matches!(r.phase, Phase::Failed | Phase::Stopped);
        let end = settle(&host, &ended).await;
        eprintln!("{name}: {:?} {}", end.phase, end.summary);
        assert_eq!(host.active_code_task().await.unwrap(), None, "{name}");
    }
    host.shutdown().await;
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_result_that_git_could_not_read_at_first_is_checked_again() {
    use boki_app::managed::{Action, Phase, Report};
    use boki_app::tasks::{Brief, TaskAction, TaskCommand};
    let (_temp, dir) = root();
    let repo = dir.join("repository");
    let fixture = common::code::CodeFixture::new();
    fixture.connect(&repo, "one/shop");
    fixture.set_sha(git(&repo, &["rev-parse", "HEAD"]).trim());
    fixture.run_launches();
    let host = open_real_host(
        PersonalHostConfig::new(
            dir.join("data"),
            "boki-desktop",
            TenantId::new("tenant-managed").unwrap(),
        )
        .without_local_agent()
        .with_code_socket(fixture.socket())
        .with_github_cli(fixture.gh())
        .with_runtime_source(RuntimeSource::WorkerBinary(find_boki_worker_binary()))
        .with_runtime_executable("pi", find_pi_runtime_binary()),
    );
    let model = Model::default();
    host.save_provider("local", "openai-chat", &model.serve().await, "test", KEY)
        .unwrap();
    host.bootstrap_host().await.unwrap();
    let command = async |request: &str, action| {
        let request = request.into();
        let done = host.task_command(TaskCommand { request, action }).await;
        done.unwrap()
    };
    let register = TaskAction::Register {
        folder: repo.to_str().unwrap().into(),
        target: None,
    };
    let project = command("register", register).await.id;
    let calls = json!([["write", {"path": "made.txt", "content": "made\n"}]]);
    let brief = Brief {
        title: "Write".into(),
        goal: format!("Write. [[calls]] {calls}"),
        ..Brief::default()
    };
    let create = TaskAction::Create {
        project,
        brief,
        source: None,
        parent: None,
    };
    let task = command("create", create).await;
    let manage = async |action| {
        let told = host.manage(&task.id, task.revision, action).await;
        told.unwrap().unwrap()
    };
    let start: Report = manage(Action::Start).await;
    let ask = until_host(&host, 40, |s| {
        let mut asked = s.pending_approvals.iter();
        asked.find(|a| a.thread_id == start.thread).cloned()
    });
    let ask = ask.await;
    manage(Action::Inspect).await;
    let nested = Path::new(&start.checkout).join("nested");
    git(Path::new(&start.checkout), &["init", "-q", "nested"]);
    host.decide_thread_approval(&ask.thread_id, &ask.approval_id, true, "Approve")
        .await
        .unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let report = manage(Action::Inspect).await;
            if matches!(report.phase, Phase::Failed | Phase::Review) {
                return report;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    let ended = ended.await.expect("the run ends");
    assert_eq!(ended.phase, Phase::Failed, "{}", ended.summary);
    std::fs::remove_dir_all(nested).unwrap();
    let again = manage(Action::Inspect).await;
    assert_eq!(again.phase, Phase::Review, "{}", again.summary);
    assert!(again.diff.contains("made.txt"));
    host.shutdown().await;
}
