//! Real backend bridge wiring `byok-rust` (P1 `Client::in_process`, P3a `Live` snapshot cache,
//! P3b `Runs::pending_approval` / `decide_approval`), `byok_bot_collaboration`
//! (`rules::decide_once` coalescing & `Receipt` idempotency), and `boki-remote` (`ADR-0079`
//! default-off loopback listener + `PhoneCommitCoordinator` revocation fence).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env::consts::EXE_SUFFIX;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::future::Future;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::attachments;
use crate::board::reports::tools as report_tools;
use crate::connectors::outlook;
use async_trait::async_trait;
use boki_remote::{PhoneRemoteMethod, RemoteBridgeHandler, RemoteRpcError, RemoteRpcResult};
use byok_bot_collaboration::content::Model as BotModel;
use byok_bot_collaboration::outbox::Outbox;
use byok_bot_collaboration::rules::{
    Account as BotAccount, Block, Bot, Coalesce, Command as BotCommand, Decision as BotDecision,
    Ending, Failure as TurnFailure, Idle, Limits, Live as BotLive, Message as BotMessage, Need,
    OutboxItem, Receipt as BotReceipt, Reply as BotReply, Request as BotRequest,
    Source as TurnSource, Status, Thread as BotThread, Title, Turn, Verdict as CardVerdict,
    decide_once,
};
use byok_bot_collaboration::store::{
    Call as BotCall, Error as BotStoreError, Intent, Request as BotStoreRequest,
};
use byok_bot_collaboration::turns::{
    Choice as SeatChoice, DeviceLimit, Parts as TurnParts, Place as TurnPlace, Placed,
    Product as TurnProduct, Profile as BotProfile, Said, Turns,
};
use byok_bot_collaboration::views::{Listed, PAGE_MAX, ThreadView, TurnView, Views, Which};
use byok_bot_collaboration::{BotId, CardId, PersonId, QuestionId, ThreadId, TurnId as BotTurnId};
use byok_brain::{AccountStatus, Brain as _, Descriptor, Launch, probe as probe_runtime};
use byok_device::accounts::{
    AccountError, Accounts, LoginInteraction, LoginOutcome, LoginTarget, SignInChallenge,
};
use byok_device::admission::TaskAdmission;
use byok_device::brains::{Brains, Candidate};
use byok_device::connection::{HttpTransport, Introduction};
use byok_device::environment as device_env;
use byok_device::executions::Executions;
use byok_device::gateway::{
    RemoteAuth, RemoteError, RemoteMcpStore, RemoteSecret, RemoteSecretChange, RemoteServerRecord,
    RemoteSpec,
};
use byok_device::home::{DeviceRoot, HomeError};
use byok_device::http::{Client, IN_PROCESS_ORIGIN};
use byok_device::identity::{Identity, IdentityError, Secrets};
use byok_device::mailbox::Connection;
use byok_device::plugins::{PluginError, Plugins};
use byok_device::providers::{
    Capabilities, KeyChange, KeyState, Profile as StoredProviderProfile, Protocol, Provider,
    ProviderError, ProviderKey, ProviderProfileRef, Providers,
};
use byok_device::skills::{SkillError, Skills};
use byok_device::tasks::{TaskOutbox, Tasks};
use byok_device::worker::Workers;
use byok_device::workspaces::{AgentWorkspaces, Place};
use byok_host::extensions::Registry as ExtensionRegistry;
use byok_host::http::{
    AddressKey, App, Environment, Failure, Live, Login, Owner, Results, Seen, Settings, Usage,
    Watch,
};
use byok_host::runs::{ApprovalError, ApprovalVerdict, PendingApproval};
use byok_kernel::retention::Keep;
use byok_kernel::{AttemptId, Digest, InstallationId, RunId, TenantId};
use byok_platform::directory::{Directory, Kind};
use byok_platform::key_store::{KeyStoreError, MAX_SECRET_BYTES};
use byok_remote::{
    ActivePairingView, DirectRoute, FilePhoneStore, HostKeyMaterial, LanDirectConfig,
    ListenerConfig, ListenerError, MobileRemoteService, PairedPhoneStore, PhoneStoreError,
    RelayConfig, RelayConnectionState, RemoteEventSender, RevocationRecord, RevocationStore,
    now_unix_ms,
};
use byok_store::blobs::Limits as BlobLimits;
use byok_store::runs::RunStore;
use byok_store::{
    Applied, FileBlobs, Mailbox, SqliteJournal, SqliteMailbox, SqliteProfileStore, SqliteStore,
    StoreError,
};
use byok_wire::direct_channel::{HostKeys, PhoneId};
use byok_wire::hpke::P256PrivateKey;
use byok_wire::v10::common::{HarnessId, ReasoningEffort, SkillId};
use byok_wire::v10::event::{
    AgentEvent, HARNESS_TODO_TOOLS, ReceivedEvent, ToolValue, is_readable_todo_result,
};
use byok_wire::v10::lifecycle::{AwaitApproval, Progress};
use byok_wire::v10::offer::{
    EgressPolicy, ExecutionTarget, HarnessSelection, HarnessTarget, ModelId,
};
use byok_wire::v10::{Checked, MessageType, Payload, UniqueList};
use http::request::Parts;
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use zeroize::Zeroizing;

use crate::agents::LocalAgents;
use crate::board::{self, Agent, Board, BoardAction, ChannelsStore, Coordinator};
use crate::quota::{CheckFailure, Heard, Quota, QuotaState, Readings, SignIn};
use crate::store::{
    AgentChoice, AgentState, LocalAgent, McpOwner, McpProblem, McpTool, ProviderAccess,
    ProviderDraft, ProviderKeyState, ProviderModel, ProviderPreset, ProviderRoute,
};
use crate::tasks::{TaskCommand, TaskDone, TaskError, TaskQuery, TaskStore, TaskView};
use byok_bot_collaboration::rules::{Audience, Standing};
use byok_device::{
    assertions::Assertions,
    gateway,
    toolsets::{Toolset, Toolsets},
};
use byok_wire::v10::common::ToolsetId;
use http_body_util::{Either, Full};

const TOOL_AUDIENCE: &str = "boki-tools";
const TOOL_PATH: &str = "/boki/tools";
struct BoardAccounts;
#[async_trait]
impl byok_host::http::Accounts for BoardAccounts {
    async fn connection(
        &self,
        _: byok_host::extensions::Caller<'_>,
        _: &str,
    ) -> Result<Option<String>, Failure> {
        Ok(None)
    }
}
fn remote_tool(name: &str) -> Result<byok_device::toolsets::RemoteToolset, BridgeError> {
    Ok(byok_device::toolsets::RemoteToolset {
        id: ToolsetId::new(name).map_err(|e| BridgeError::InvalidInput(e.to_string()))?,
        approver: None,
        gate: None,
    })
}
fn reserved_toolset(id: &str) -> bool {
    let normalized = id.replace('_', "-");
    matches!(
        normalized.as_str(),
        board::TOOLSET | outlook::ID | report_tools::ID
    )
}
fn toolset_id() -> ToolsetId {
    ToolsetId::new(board::TOOLSET).expect("fixed BBS id")
}

/// Secret slot storing the 64-byte Host keypair (`sign_32 || kem_32`) in `Secrets`.
pub const HOST_KEYS_SECRET_NAME: &str = "boki.remote.host-keys.v1";

const MAX_SECRET_NAME_BYTES: usize = 120;

/// The most tokens of one model answer when the owner sets no limit.
pub const DEFAULT_OUTPUT_TOKENS: u64 = 8_192;
/// Below this a tool call may not fit. The top leaves most of the context window to the input.
const OUTPUT_TOKENS: std::ops::RangeInclusive<u64> = 256..=32_768;

/// Default blob storage limits for the Personal Host SQLite/file store.
pub const DEFAULT_BLOB_LIMITS: BlobLimits = BlobLimits {
    blob: 16 * 1024 * 1024,
    tenant: 64 * 1024 * 1024,
    uploads: 4,
};

pub(crate) const DEFAULT_BOT_ID: &str = "boki";
const DEFAULT_OWNER_ID: &str = "owner";
const DEFAULT_MAIN_THREAD_ID: &str = "thread-main";
const DEFAULT_HARNESS_ID: &str = "pi";
/// What [`PersonalHostConfig::fallback_selection`] is called where a model is named.
const DEVICE_DEFAULT: &str = "device-default";
const LOOKING: &str = "Boki is looking for the agents on this computer.";
const DEFAULT_BOT_INSTRUCTIONS: &str =
    "You are Boki, the owner's personal agent running on their desktop Personal Host.";
const WORKER_BIN_ENV: &str = "BOKI_WORKER_BIN";
const WORKER_BIN_NAME: &str = "boki-worker";
const MAX_LIVE_STEPS: usize = 64;
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const MAILBOX_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);
const PUMP_MAX_WAIT: Duration = Duration::from_secs(5);
const PUMP_MIN_WAIT: Duration = Duration::from_millis(10);
const TURN_WAIT_MS: u64 = 60 * 60_000;
pub(crate) const TURN_CONTEXT_BYTES: usize = 32_768;
const ACCOUNT_LOGIN_DEADLINE: Duration = Duration::from_secs(300);
/// The worker has to start, and a CLI gets 25 seconds for each of the two questions.
const QUOTA_WITHIN: Duration = Duration::from_secs(75);

/// System-clock `Environment` implementation backed by OS CSPRNG (`getrandom::fill`).
#[derive(Debug, Default)]
pub struct HostClock;

#[async_trait]
impl Environment for HostClock {
    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }

    fn fill_random(&self, bytes: &mut [u8]) {
        // OS CSPRNG failure is unrecoverable for cryptographic Host tokens and pairing codes.
        #[allow(clippy::expect_used)]
        getrandom::fill(bytes).expect("OS CSPRNG unavailable");
    }

    async fn sleep(&self, at_most: u64) {
        tokio::time::sleep(Duration::from_millis(at_most)).await;
    }

    fn failed(&self, failure: &Failure) {
        log::error!("byok-host internal error: {failure}");
    }
}

/// Keeps complete task payloads in this process. Artifact storage attaches separately.
#[derive(Debug, Default)]
pub struct InMemoryResults {
    kept: Mutex<Vec<(Digest, String)>>,
}

impl InMemoryResults {
    pub fn len(&self) -> usize {
        self.kept.lock().map(|v| v.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl Results for InMemoryResults {
    async fn keep(
        &self,
        _tenant: &TenantId,
        _attempt: &AttemptId,
        digest: &Digest,
        payload: &str,
    ) -> Result<(), Failure> {
        let mut guard = self
            .kept
            .lock()
            .map_err(|_| -> Failure { "results lock poisoned".into() })?;
        guard.push((digest.clone(), payload.to_owned()));
        Ok(())
    }
}

/// Local single-owner login rejecting unauthenticated external HTTP calls (in-process desktop
/// access uses `Owner` directly; loopback `boki-remote` enforces `byok_wire::direct_channel`).
#[derive(Debug, Default)]
pub struct LocalDenyLogin;

#[async_trait]
impl Login for LocalDenyLogin {
    async fn owner(&self, _request: &Parts) -> Result<Option<Owner>, Failure> {
        Ok(None)
    }
}

/// In-memory `Secrets` store keeping device identity secrets off plaintext disk.
#[derive(Clone, Debug, Default)]
pub struct MemorySecrets(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);

impl Secrets for MemorySecrets {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, KeyStoreError> {
        let guard = self
            .0
            .lock()
            .map_err(|_| KeyStoreError::Unavailable("lock poisoned"))?;
        Ok(guard.get(name).cloned())
    }

    fn write(&self, name: &str, secret: &[u8]) -> Result<(), KeyStoreError> {
        let mut guard = self
            .0
            .lock()
            .map_err(|_| KeyStoreError::Unavailable("lock poisoned"))?;
        guard.insert(name.to_owned(), secret.to_vec());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
        let mut guard = self
            .0
            .lock()
            .map_err(|_| KeyStoreError::Unavailable("lock poisoned"))?;
        guard.remove(name);
        Ok(())
    }
}

/// Reference-counted `Secrets` handle letting `Identity`, `Providers`, `RemoteMcpStore`, and
/// Host key custody share one authority.
#[derive(Clone)]
pub struct SharedSecrets(Arc<dyn Secrets>);

impl SharedSecrets {
    pub fn new(secrets: Arc<dyn Secrets>) -> Self {
        Self(secrets)
    }
}

impl fmt::Debug for SharedSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedSecrets")
            .field("file", &self.0.file())
            .finish()
    }
}

impl Secrets for SharedSecrets {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, KeyStoreError> {
        self.0.read(name)
    }

    fn write(&self, name: &str, secret: &[u8]) -> Result<(), KeyStoreError> {
        self.0.write(name, secret)
    }

    fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
        self.0.delete(name)
    }

    fn file(&self) -> Option<&Path> {
        self.0.file()
    }
}

/// Directory-backed `Secrets` strictly for isolated temp-root headless tests so `cargo test` and
/// `nsh test` persist secrets across restarts without prompting the macOS login Keychain.
///
/// Uses `byok_platform::directory::Directory` (`0700` dir, `0600` `O_CREAT|O_EXCL|O_NOFOLLOW` temp
/// file, `sync_all`, atomic `rename`, parent dir `sync`, and zeroized read buffers).
pub struct FileSecrets {
    path: PathBuf,
    directory: Mutex<Directory>,
}

impl fmt::Debug for FileSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileSecrets")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl FileSecrets {
    /// Opens or creates a private `0700` secret directory without following symlinks.
    pub fn open(root: &Path) -> Result<Self, KeyStoreError> {
        if !root.is_absolute() {
            return Err(KeyStoreError::Refused(
                "secret directory path must be absolute",
            ));
        }
        let directory = Directory::create(root).map_err(map_secret_io_error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = directory
                .as_file()
                .metadata()
                .map_err(map_secret_io_error)?
                .permissions()
                .mode();
            if mode & 0o077 != 0 {
                return Err(KeyStoreError::Refused(
                    "secret directory must not be accessible to group or others",
                ));
            }
        }
        Ok(Self {
            path: root.to_owned(),
            directory: Mutex::new(directory),
        })
    }

    fn entry_name(name: &str) -> Result<String, KeyStoreError> {
        if name.is_empty() || name.contains('\0') || name.len() > MAX_SECRET_NAME_BYTES {
            return Err(KeyStoreError::Name);
        }
        let mut encoded = String::with_capacity(2 + name.len() * 2);
        encoded.push_str("s-");
        for byte in name.as_bytes() {
            use std::fmt::Write as _;
            let _ = write!(encoded, "{byte:02x}");
        }
        Ok(encoded)
    }
}

fn map_secret_io_error(error: io::Error) -> KeyStoreError {
    if error.kind() == ErrorKind::InvalidInput {
        return KeyStoreError::Refused("symlink or invalid secret path rejected");
    }
    #[cfg(unix)]
    if error.raw_os_error() == Some(40) || error.raw_os_error() == Some(62) {
        return KeyStoreError::Refused("symlink secret path rejected");
    }
    KeyStoreError::System(error.raw_os_error().unwrap_or(-1))
}

pub(crate) fn write_private_atomic(
    dir: &Directory,
    entry: &str,
    tmp_prefix: &str,
    bytes: &[u8],
) -> io::Result<()> {
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let (mut file, tmp_name) = loop {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let candidate = format!(".{tmp_prefix}-{}-{seq}.tmp", std::process::id());
        match dir.create_new_file(Path::new(&candidate)) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Ok(file) => break (file, candidate),
            Err(error) => return Err(error),
        }
    };
    let tmp_path = Path::new(&tmp_name);
    let commit = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        dir.move_to(tmp_path, dir, Path::new(entry))?;
        dir.sync()
    })();
    if let Err(error) = commit {
        let _ = dir.remove_file(tmp_path);
        return Err(error);
    }
    Ok(())
}

const PINNED_SKILLS_FILE: &str = "pinned-skills.json";
const MAX_PINNED_SKILLS_BYTES: usize = 256 * 1024;
const PINNED_SKILLS_SCHEMA_VERSION: u64 = 1;

/// Durable manifest of user-pinned external skill directories (`<device>/pinned-skills.json`).
///
/// `byok_device::skills::Skills::pin` is in-memory only (only `<device>/skills/*` and installed
/// plugins are scanned on open), so persisting external `(skill_id -> canonical_path)` mappings
/// keeps user-pinned skills intact across Desktop restarts while preserving tamper detection.
struct PinnedSkillsStore {
    directory: Directory,
    entries: Mutex<BTreeMap<String, PathBuf>>,
}

impl PinnedSkillsStore {
    fn open(device_dir: &Path) -> Result<Self, BridgeError> {
        let directory = Directory::open(device_dir)?;
        let rel = Path::new(PINNED_SKILLS_FILE);
        let entries = match directory.kind(rel) {
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(BridgeError::Io(error)),
            Ok(Kind::Link) => {
                return Err(BridgeError::InvalidInput(
                    "pinned-skills.json must not be a symlink".to_owned(),
                ));
            }
            Ok(Kind::Directory | Kind::Other) => {
                return Err(BridgeError::InvalidInput(
                    "pinned-skills.json must be a regular file".to_owned(),
                ));
            }
            Ok(Kind::File) => {
                let mut file = directory.open_file(rel)?;
                let len = file.metadata()?.len();
                if len > MAX_PINNED_SKILLS_BYTES as u64 {
                    return Err(BridgeError::InvalidInput(
                        "pinned-skills.json exceeds size limit".to_owned(),
                    ));
                }
                let mut raw = Vec::with_capacity(len as usize);
                file.read_to_end(&mut raw)?;
                if raw.len() > MAX_PINNED_SKILLS_BYTES {
                    return Err(BridgeError::InvalidInput(
                        "pinned-skills.json exceeds size limit".to_owned(),
                    ));
                }
                parse_pinned_skills(&raw)?
            }
        };
        Ok(Self {
            directory,
            entries: Mutex::new(entries),
        })
    }

    fn entries(&self) -> Result<Vec<(String, PathBuf)>, BridgeError> {
        let guard = self
            .entries
            .lock()
            .map_err(|_| BridgeError::Bootstrap("pinned skills lock poisoned".to_owned()))?;
        Ok(guard.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
    }

    fn insert(&self, id: String, path: PathBuf) -> Result<(), BridgeError> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| BridgeError::Bootstrap("pinned skills lock poisoned".to_owned()))?;
        let previous = guard.insert(id.clone(), path);
        if let Err(err) = self.persist(&guard) {
            match previous {
                Some(old) => {
                    guard.insert(id, old);
                }
                None => {
                    guard.remove(&id);
                }
            }
            return Err(err);
        }
        Ok(())
    }

    fn remove(&self, id: &str) -> Result<bool, BridgeError> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| BridgeError::Bootstrap("pinned skills lock poisoned".to_owned()))?;
        let Some(previous) = guard.remove(id) else {
            return Ok(false);
        };
        if let Err(err) = self.persist(&guard) {
            guard.insert(id.to_owned(), previous);
            return Err(err);
        }
        Ok(true)
    }

    fn persist(&self, entries: &BTreeMap<String, PathBuf>) -> Result<(), BridgeError> {
        let mut skills_map = serde_json::Map::with_capacity(entries.len());
        for (id, path) in entries {
            let text = path.to_str().ok_or_else(|| {
                BridgeError::InvalidInput(format!("skill `{id}` path must be valid UTF-8"))
            })?;
            skills_map.insert(id.clone(), Value::String(text.to_owned()));
        }
        let body = json!({
            "schemaVersion": PINNED_SKILLS_SCHEMA_VERSION,
            "skills": skills_map,
        });
        let encoded = serde_json::to_vec(&body)
            .map_err(|e| BridgeError::InvalidInput(format!("failed to encode pins: {e}")))?;
        write_private_atomic(
            &self.directory,
            PINNED_SKILLS_FILE,
            "boki-pinned-skills",
            &encoded,
        )?;
        Ok(())
    }
}

fn parse_pinned_skills(raw: &[u8]) -> Result<BTreeMap<String, PathBuf>, BridgeError> {
    let value: Value = serde_json::from_slice(raw)
        .map_err(|e| BridgeError::InvalidInput(format!("corrupt pinned-skills.json: {e}")))?;
    let Some(obj) = value.as_object() else {
        return Err(BridgeError::InvalidInput(
            "pinned-skills.json must be a JSON object".to_owned(),
        ));
    };
    for key in obj.keys() {
        if key != "schemaVersion" && key != "skills" {
            return Err(BridgeError::InvalidInput(format!(
                "unknown field `{key}` in pinned-skills.json"
            )));
        }
    }
    if obj.get("schemaVersion").and_then(Value::as_u64) != Some(PINNED_SKILLS_SCHEMA_VERSION) {
        return Err(BridgeError::InvalidInput(
            "unsupported pinned-skills.json schemaVersion".to_owned(),
        ));
    }
    let Some(skills_obj) = obj.get("skills").and_then(Value::as_object) else {
        return Err(BridgeError::InvalidInput(
            "pinned-skills.json `skills` must be an object".to_owned(),
        ));
    };
    let mut entries = BTreeMap::new();
    for (id, val) in skills_obj {
        SkillId::new(id.as_str()).map_err(|e| {
            BridgeError::InvalidInput(format!(
                "invalid skill id `{id}` in pinned-skills.json: {e}"
            ))
        })?;
        let Some(path_str) = val.as_str() else {
            return Err(BridgeError::InvalidInput(format!(
                "pinned skill `{id}` path must be a string"
            )));
        };
        let path = PathBuf::from(path_str);
        if !path.is_absolute() {
            return Err(BridgeError::InvalidInput(format!(
                "pinned skill `{id}` path must be absolute"
            )));
        }
        entries.insert(id.clone(), path);
    }
    Ok(entries)
}

impl Secrets for FileSecrets {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, KeyStoreError> {
        let entry = Self::entry_name(name)?;
        let dir = self
            .directory
            .lock()
            .map_err(|_| KeyStoreError::Unavailable("lock poisoned"))?;
        let rel = Path::new(&entry);
        match dir.kind(rel) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(map_secret_io_error(error)),
            Ok(Kind::Link) => {
                return Err(KeyStoreError::Refused("secret entry must not be a symlink"));
            }
            Ok(Kind::Directory | Kind::Other) => {
                return Err(KeyStoreError::Refused(
                    "secret entry must be a regular file",
                ));
            }
            Ok(Kind::File) => {}
        }
        let mut file = dir.open_file(rel).map_err(map_secret_io_error)?;
        let len = file.metadata().map_err(map_secret_io_error)?.len();
        if len > MAX_SECRET_BYTES as u64 {
            return Err(KeyStoreError::Refused("secret entry exceeds size limit"));
        }
        let mut buf = Zeroizing::new(Vec::with_capacity(len as usize));
        file.read_to_end(&mut buf).map_err(map_secret_io_error)?;
        if buf.len() > MAX_SECRET_BYTES {
            return Err(KeyStoreError::Refused("secret entry exceeds size limit"));
        }
        Ok(Some(std::mem::take(&mut *buf)))
    }

    fn write(&self, name: &str, secret: &[u8]) -> Result<(), KeyStoreError> {
        let entry = Self::entry_name(name)?;
        if !(1..=MAX_SECRET_BYTES).contains(&secret.len()) {
            return Err(KeyStoreError::Length);
        }
        let dir = self
            .directory
            .lock()
            .map_err(|_| KeyStoreError::Unavailable("lock poisoned"))?;
        let buf = Zeroizing::new(secret.to_vec());
        write_private_atomic(&dir, &entry, "boki-secret", &buf).map_err(map_secret_io_error)
    }

    fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
        let entry = Self::entry_name(name)?;
        let dir = self
            .directory
            .lock()
            .map_err(|_| KeyStoreError::Unavailable("lock poisoned"))?;
        match dir.remove_file(Path::new(&entry)) {
            Ok(()) => dir.sync().map_err(map_secret_io_error),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(map_secret_io_error(error)),
        }
    }

    fn file(&self) -> Option<&Path> {
        Some(&self.path)
    }
}

/// Loads the durable 64-byte Host keypair (`sign_32 || kem_32`) from `secrets`, or generates and
/// stores one on first boot so restarts preserve the exact `HostKeyId`.
pub fn load_or_generate_host_keys(
    secrets: &dyn Secrets,
) -> Result<(P256PrivateKey, Arc<HostKeys>), BridgeError> {
    open_identity(secrets, None)
}

pub(crate) fn desktop_identity(
    secrets: &dyn Secrets,
    root: &Path,
) -> Result<(P256PrivateKey, Arc<HostKeys>), BridgeError> {
    let dir = Directory::open(root)?;
    let _lock = dir.try_lock().map_err(|e| {
        log::warn!("Profile lock: {e}");
        BridgeError::HostKeys("Boki is already open.".into())
    })?;
    open_identity(secrets, Some((root, &dir)))
}

fn open_identity(
    secrets: &dyn Secrets,
    profile: Option<(&Path, &Directory)>,
) -> Result<(P256PrivateKey, Arc<HostKeys>), BridgeError> {
    const ID: &str = "host-identity.v1";
    let mut pinned = None;
    if let Some((_, dir)) = profile {
        match dir.open_file(Path::new(ID)) {
            Ok(mut f) => {
                let mut id = String::new();
                std::io::Read::read_to_string(&mut f, &mut id)?;
                pinned = Some(id);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    let pair = if let Some(existing) = secrets.read(HOST_KEYS_SECRET_NAME)? {
        let raw = Zeroizing::new(existing);
        let (_material, sign_key, host_keys) =
            HostKeyMaterial::from_bytes(&raw).map_err(|e| BridgeError::HostKeys(e.to_string()))?;
        (sign_key, host_keys)
    } else {
        if let Some((root, _)) = profile
            && (pinned.is_some()
                || root.join("host/byok.sqlite").try_exists()?
                || byok_remote::phones_path(root).try_exists()?)
        {
            return Err(BridgeError::HostKeys("Boki can’t find its key in this computer’s keychain. Bring back the keychain you used with Boki, then try again.".into()));
        }
        let (material, sign_key, host_keys) =
            HostKeyMaterial::generate().map_err(|e| BridgeError::HostKeys(e.to_string()))?;
        secrets.write(HOST_KEYS_SECRET_NAME, material.as_bytes())?;
        (sign_key, host_keys)
    };
    if let Some((_, dir)) = profile {
        let id = pair.1.identity().id().to_string();
        match pinned {
            Some(previous) if previous!=id=> return Err(BridgeError::HostKeys("The key in this computer’s keychain belongs to another Boki. Bring back the keychain you used with this one, then try again.".into())),
            Some(_)=>{},
            None=>dir.replace_file(Path::new(ID),id.as_bytes(),None).map_err(|e|BridgeError::HostKeys(format!("Cannot save the host identity: {e}")))?,
        }
    }
    Ok(pair)
}

/// How the embedded in-process `byok-device` runner discovers agent runtimes.
#[derive(Debug, Clone, Default)]
pub enum RuntimeSource {
    /// Looks for `BOKI_WORKER_BIN`, sibling `boki-worker`, or parent `boki-worker`.
    /// When absent, logs a warning and leaves the embedded device loop disabled.
    #[default]
    AutoWorker,
    /// Uses an explicit worker binary path; fails closed if missing or unreadable.
    WorkerBinary(PathBuf),
    /// Uses an explicit in-process candidate list (for example `ScriptedBrain` tests).
    Candidates(Vec<Candidate>),
    /// Disables the embedded device loop (for low-level wire v10 protocol tests).
    Disabled,
}

/// Configuration for the in-process Desktop Personal Host bridge.
#[derive(Debug, Clone)]
pub struct PersonalHostConfig {
    code_socket: Option<crate::tasks::CoreSocket>,
    github_cli: PathBuf,
    user_environment: Option<BTreeMap<OsString, OsString>>,
    pub storage_root: PathBuf,
    pub product_id: String,
    pub tenant_id: TenantId,
    pub live_snapshot_bytes: usize,
    pub account_descriptors: Vec<Descriptor>,
    pub runtime_source: RuntimeSource,
    pub runtime_executables: BTreeMap<String, PathBuf>,
    pub host_approves: bool,
    pub device_default_harness: String,
    pub bot_instructions: String,
    pub fallback_selection: Option<ExecutionTarget>,
    /// A Bot without a model works with a signed-in agent of this computer.
    pub prefers_local_agent: bool,
}

impl PersonalHostConfig {
    pub fn new(
        storage_root: impl Into<PathBuf>,
        product_id: impl Into<String>,
        tenant_id: TenantId,
    ) -> Self {
        Self {
            code_socket: None,
            github_cli: PathBuf::from("gh"),
            user_environment: None,
            storage_root: storage_root.into(),
            product_id: product_id.into(),
            tenant_id,
            live_snapshot_bytes: Live::DEFAULT_SNAPSHOT_BYTES,
            account_descriptors: Vec::new(),
            runtime_source: RuntimeSource::AutoWorker,
            runtime_executables: BTreeMap::new(),
            host_approves: true,
            device_default_harness: DEFAULT_HARNESS_ID.to_owned(),
            bot_instructions: DEFAULT_BOT_INSTRUCTIONS.to_owned(),
            fallback_selection: None,
            prefers_local_agent: true,
        }
    }

    /// For a test that must not depend on what its computer has.
    pub fn without_local_agent(mut self) -> Self {
        self.prefers_local_agent = false;
        self
    }

    pub fn with_code_socket(mut self, socket: impl Into<crate::tasks::CoreSocket>) -> Self {
        self.code_socket = Some(socket.into());
        self
    }

    pub fn with_github_cli(mut self, executable: PathBuf) -> Self {
        self.github_cli = executable;
        self
    }

    /// What `git`, `gh` and the checks of a project see of the user. Without it, the first two see the
    /// environment of this process, and the checks the one of the login shell.
    pub fn with_user_environment(mut self, environment: BTreeMap<OsString, OsString>) -> Self {
        self.user_environment = Some(environment);
        self
    }

    pub fn with_account_descriptors(mut self, descriptors: Vec<Descriptor>) -> Self {
        self.account_descriptors = descriptors;
        self
    }

    pub fn with_runtime_source(mut self, source: RuntimeSource) -> Self {
        self.runtime_source = source;
        self
    }

    pub fn with_runtime_executable(
        mut self,
        runtime_id: impl Into<String>,
        path: impl Into<PathBuf>,
    ) -> Self {
        self.runtime_executables
            .insert(runtime_id.into(), path.into());
        self
    }

    pub fn with_host_approves(mut self, host_approves: bool) -> Self {
        self.host_approves = host_approves;
        self
    }

    pub fn with_device_default_harness(mut self, harness_id: impl Into<String>) -> Self {
        self.device_default_harness = harness_id.into();
        self
    }

    pub fn with_bot_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.bot_instructions = instructions.into();
        self
    }

    /// Configures a fallback `ExecutionTarget` (such as `device-default`) used when no ready
    /// provider profile exists (intended for `ScriptedBrain` tests).
    pub fn with_fallback_selection(mut self, target: ExecutionTarget) -> Self {
        self.fallback_selection = Some(target);
        self
    }
}

/// Errors produced while opening or operating [`PersonalHostBridge`].
#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("device root error: {0}")]
    DeviceRoot(#[from] HomeError),
    #[error("identity error: {0}")]
    Identity(#[from] IdentityError),
    #[error("key store error: {0}")]
    KeyStore(#[from] KeyStoreError),
    #[error("host key error: {0}")]
    HostKeys(String),
    #[error("phone store error: {0}")]
    PhoneStore(#[from] PhoneStoreError),
    #[error("account error: {0}")]
    Account(#[from] AccountError),
    #[error("provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("skill error: {0}")]
    Skill(#[from] SkillError),
    #[error("plugin error: {0}")]
    Plugin(#[from] PluginError),
    #[error("remote MCP error: {0}")]
    RemoteMcp(#[from] RemoteError),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("the sign-in changed during the check")]
    SignInChanged,
    #[error("collaboration error: {0}")]
    Collaboration(#[from] BotStoreError),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("blob store error: {0}")]
    Blob(#[from] byok_store::blobs::BlobError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("remote listener error: {0}")]
    Remote(#[from] ListenerError),
    #[error("approval error: {0}")]
    Approval(#[from] ApprovalError),
    #[error("random source error: {0}")]
    Random(String),
    #[error("bootstrap error: {0}")]
    Bootstrap(String),
}

/// Plain thread snapshot exported to the desktop UI runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostThreadSnapshot {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub is_main: bool,
    pub status_slug: String,
    pub needs_you_reason: Option<String>,
    pub review_seq: u64,
    pub unread: bool,
    pub active_turn_id: Option<String>,
    pub runtime_label: String,
    pub tool_gate_supported: bool,
}

/// Plain message snapshot exported to the desktop UI runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostMessageSnapshot {
    pub key: String,
    pub thread_id: String,
    pub request_key: Option<String>,
    pub turn_id: Option<String>,
    pub author_kind: String,
    pub text: String,
    pub delivery_note: Option<String>,
    pub coalesced: bool,
}

/// Plain pending approval snapshot projected from SQLite `Runs::pending_approval` + metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostApprovalSnapshot {
    pub bot_id: String,
    pub thread_id: String,
    pub approval_id: String,
    pub attempt_id: String,
    pub turn_id: String,
    pub actor: String,
    pub target: String,
    pub impact: String,
    pub tool_name: Option<String>,
    /// See [`PersonalHostBridge::always_allow`].
    pub may_always_allow: bool,
}

/// Plain `Live` step snapshot exported to the desktop UI runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostLiveStepSnapshot {
    pub seq: u64,
    pub turn_id: String,
    pub summary: String,
    pub detail: Option<String>,
}

/// Plain `todo_progress` item exported to the desktop UI runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTodoSnapshot {
    pub id: String,
    pub label: String,
    pub done: bool,
}

/// Plain paired/revoked phone record exported to the desktop UI runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPairedPhoneSnapshot {
    pub phone_id: String,
    pub device_name: String,
    pub paired_at: String,
    pub last_seen: String,
    pub revoked: bool,
}

/// Plain loopback/relay/direct status snapshot exported to the desktop UI runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPairingSnapshot {
    pub listener_enabled: bool,
    pub bind_addr: String,
    pub pairing_uri: Option<String>,
    pub qr_expires_in_secs: u64,
    pub host_port_count: u16,
    pub relay_enabled: bool,
    pub relay_state: RelayConnectionState,
    pub lan_direct_enabled: bool,
    pub discovered_routes: Vec<DirectRoute>,
}

/// Interactive desktop account login lifecycle snapshot (desktop-only; never projected to mobile).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HostAccountLoginSnapshot {
    #[default]
    Idle,
    Running {
        runtime: String,
        account_id: Option<String>,
        url: Option<String>,
        user_code: Option<String>,
        needs_code: bool,
        code_submitted: bool,
    },
    Completed {
        runtime: String,
        account_id: String,
        summary: String,
    },
    Failed {
        runtime: String,
        message: String,
    },
}

/// Non-secret quota and status probe result of one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAccountQuotaSnapshot {
    pub runtime: String,
    pub account_id: String,
    pub verification_required: bool,
    pub quota: Quota,
}

/// Plain account snapshot projected from `byok_device::accounts::Accounts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAccountSnapshot {
    pub id: String,
    pub runtime: String,
    pub display_name: String,
    pub active: bool,
    pub paused: bool,
    pub verification_required: bool,
    /// The last check saw a sign-in that the look for agents before it did not. Turns wait for the
    /// next look.
    pub look_again: bool,
    pub is_default: bool,
    pub host_state: String,
    pub supports_login: bool,
    pub supports_quota_probe: bool,
    pub quota: QuotaState,
}

/// Plain model provider snapshot projected from `byok_device::providers::Providers` (no raw keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProviderSnapshot {
    pub profile_hash: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub output_tokens: u64,
    pub key_state: ProviderKeyState,
}

/// Plain pinned skill snapshot projected from `byok_device::skills::Skills`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSkillSnapshot {
    pub id: String,
    pub name: String,
    pub description: String,
    pub files: usize,
    pub digest: String,
}

/// Plain installed plugin snapshot projected from `byok_device::plugins::Plugins`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPluginSnapshot {
    pub name: String,
    pub version: String,
    pub skill_count: usize,
    pub mcp_count: usize,
    pub diagnostics: Vec<String>,
}

/// Plain remote MCP server snapshot projected from `byok_device::gateway::RemoteMcpStore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostMcpServerSnapshot {
    pub id: String,
    pub name: String,
    pub url: String,
    pub owner: McpOwner,
    pub auth_summary: String,
    pub has_secret: bool,
}

/// Plain URL-bound MCP allowlist entry projected from `byok_device::gateway::RemoteMcpStore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostMcpAllowlistSnapshot {
    pub server_url: String,
    pub tool_name: String,
}

/// Complete authoritative desktop snapshot returned by [`PersonalHostBridge::snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostUiSnapshot {
    pub board: Board,
    pub threads: Vec<HostThreadSnapshot>,
    pub messages: Vec<HostMessageSnapshot>,
    pub pending_approvals: Vec<HostApprovalSnapshot>,
    pub live_steps: Vec<HostLiveStepSnapshot>,
    pub todos_by_turn: BTreeMap<String, Vec<HostTodoSnapshot>>,
    pub pairing: HostPairingSnapshot,
    pub paired_phones: Vec<HostPairedPhoneSnapshot>,
    pub accounts: Vec<HostAccountSnapshot>,
    pub supported_account_runtimes: Vec<String>,
    pub account_login: HostAccountLoginSnapshot,
    pub providers: Vec<HostProviderSnapshot>,
    pub agents: Vec<LocalAgent>,
    pub looking_for_agents: bool,
    pub skills: Vec<HostSkillSnapshot>,
    pub plugins: Vec<HostPluginSnapshot>,
    pub mcp_servers: Vec<HostMcpServerSnapshot>,
    pub mcp_allowlist: Vec<HostMcpAllowlistSnapshot>,
}

struct BokiSeat {
    keys: SharedSecrets,
    remote_mcp: RemoteMcpStore,
    board: ChannelsStore,
    installation: Mutex<Option<InstallationId>>,
    providers: Arc<Providers>,
    accounts: Arc<Accounts>,
    skills: Skills,
    default_harness_id: String,
    fallback_selection: Option<ExecutionTarget>,
    agents: Arc<LocalAgents>,
    prefers_local_agent: bool,
}

/// A search for the agents of this computer. Once it has found them it lists their models.
struct Looking {
    task: JoinHandle<()>,
    has_found: Arc<AtomicBool>,
}

impl Looking {
    fn runs(&self) -> bool {
        !self.task.is_finished() && !self.has_found.load(Ordering::Acquire)
    }
}

/// What a turn runs with.
struct Seat {
    can_resume: bool,
    /// What the Bot calls it, see [`LocalAgent::choice`].
    provider: String,
    runtime: String,
    selection: HarnessSelection,
    effort: bool,
    /// The agent that brings the model, which knows how long that can think.
    agent: Option<LocalAgent>,
}

impl Seat {
    /// `chosen` for this seat, or why its model cannot do that.
    fn effort(&self, chosen: &str) -> Result<ReasoningEffort, String> {
        let model = LocalAgent::chosen(&self.provider).and_then(|choice| choice.model);
        let takes = |agent: &LocalAgent| agent.takes_effort(model, chosen);
        ReasoningEffort::new(chosen)
            .ok()
            .filter(|_| self.agent.as_ref().is_some_and(takes))
            .ok_or_else(|| {
                "This bot’s model doesn’t offer the chosen effort. Choose it again.".to_owned()
            })
    }
}

impl BokiSeat {
    fn set_installation(&self, installation: InstallationId) {
        if let Ok(mut guard) = self.installation.lock() {
            *guard = Some(installation);
        }
    }

    fn installation(&self) -> Option<InstallationId> {
        self.installation.lock().ok().and_then(|g| g.clone())
    }

    /// Whether the owner has added a model, ready or not.
    fn has_profiles(&self) -> Result<bool, StoreError> {
        let rows = self.providers.list();
        Ok(!rows
            .map_err(|err| StoreError::Backend(Box::new(err)))?
            .is_empty())
    }

    /// What the owner chose for the bot, whatever the turn is about.
    async fn preferred(&self, bot: &BotId) -> Result<Option<String>, StoreError> {
        let preferred = self.board.preferred(bot).await;
        let preferred = preferred.map_err(|e| StoreError::Backend(e.into()))?;
        Ok(preferred.and_then(|v| v.value))
    }

    fn ready_profiles(&self) -> Result<Vec<StoredProviderProfile>, StoreError> {
        let rows = self
            .providers
            .list()
            .map_err(|err| StoreError::Backend(Box::new(err)))?;
        let mut ready = Vec::new();
        for row in rows {
            match row {
                Ok(profile) if profile.key != KeyState::Missing => ready.push(profile),
                Ok(_) => {}
                Err(err) => {
                    log::error!("Skipping unreadable provider profile during placement: {err}");
                }
            }
        }
        Ok(ready)
    }

    fn pinned_skills(&self) -> Option<UniqueList<SkillId, 1, 16>> {
        let skill_ids: Vec<SkillId> = self.skills.list().into_iter().map(|s| s.id).collect();
        if (1..=16).contains(&skill_ids.len()) {
            UniqueList::new(skill_ids).ok()
        } else {
            None
        }
    }

    fn resolve_account_for_runtime(
        &self,
        runtime: &str,
        thread: &BotThread,
    ) -> Result<(BotAccount, Option<byok_wire::v10::common::Uuid>), String> {
        match thread.account() {
            None | Some(BotAccount::Default) => Ok((BotAccount::Default, None)),
            Some(BotAccount::Named(id)) => {
                self.accounts.resolve_for_launch(runtime, id).map_err(|e| {
                    format!("Account `{id}` for `{runtime}` {}.", e.public_reason())
                })?;
                let wire_id = byok_wire::v10::common::Uuid::new(id)
                    .map_err(|e| format!("Invalid account id `{id}`: {e}"))?;
                Ok((BotAccount::Named(id.clone()), Some(wire_id)))
            }
        }
    }

    /// `wanted` is what the owner chose for this turn, if anything.
    fn seat(&self, wanted: Option<&str>) -> Result<Result<Seat, String>, StoreError> {
        let of_agent = |agent: LocalAgent, model: Option<ModelId>| Seat {
            can_resume: agent.can_resume,
            provider: model
                .as_ref()
                .map_or_else(|| agent.choice(), |model| agent.choice_of(model.as_str())),
            runtime: agent.id.clone(),
            selection: match model {
                None => HarnessSelection::DeviceDefault {},
                Some(model_id) if agent.subscribed => HarnessSelection::Subscription { model_id },
                model_id => HarnessSelection::AdapterModel { model_id },
            },
            effort: agent.effort,
            agent: Some(agent),
        };
        if let Some(AgentChoice { agent: id, model }) = wanted.and_then(LocalAgent::chosen) {
            if id == LocalAgent::RETIRED_CURSOR {
                return Ok(Err(
                    "This agent was retired. Select Grok Build or another model for this bot."
                        .into(),
                ));
            }
            let Some(agent) = self.agents.list().into_iter().find(|a| a.id == id) else {
                let why = if self.agents.has_looked() {
                    "This bot’s agent isn’t on this computer any more."
                } else {
                    LOOKING
                };
                return Ok(Err(why.to_owned()));
            };
            if let Some(why) = agent.refusal() {
                return Ok(Err(why.to_owned()));
            }
            let model = match model.map(|model| (agent.offers(model), ModelId::new(model))) {
                None => None,
                Some((true, Ok(model))) => Some(model),
                Some(_) => {
                    return Ok(Err(
                        "This bot’s agent doesn’t offer the chosen model any more.".to_owned(),
                    ));
                }
            };
            return Ok(Ok(of_agent(agent, model)));
        }
        let ready = self.ready_profiles()?;
        let profile = match wanted {
            Some(name) => ready
                .into_iter()
                .find(|p| p.binding.profile_ref.as_str() == name),
            None => ready.into_iter().next(),
        };
        if let Some(profile) = profile {
            return Ok(Ok(Seat {
                can_resume: true,
                provider: profile.binding.profile_ref.as_str().to_owned(),
                runtime: self.default_harness_id.clone(),
                selection: HarnessSelection::ByokProfile {
                    provider_profile: profile.binding,
                    model_id: None,
                },
                effort: true,
                agent: None,
            }));
        }
        if wanted.is_none_or(|name| name == DEVICE_DEFAULT)
            && let Some(ExecutionTarget::Harness(target)) = &self.fallback_selection
        {
            return Ok(Ok(Seat {
                can_resume: true,
                provider: DEVICE_DEFAULT.to_owned(),
                runtime: target.harness_id.as_str().to_owned(),
                selection: target.selection.clone(),
                effort: true,
                agent: None,
            }));
        }
        if let Some(name) = wanted {
            return Ok(Err(format!("This bot’s model isn’t available: {name}")));
        }
        // A model that cannot be used now is still what the owner wants to be answered with.
        if self.prefers_local_agent && !self.has_profiles()? {
            let mut agents = self.agents.list().into_iter();
            if let Some(agent) = agents.find(LocalAgent::works_unchosen) {
                return Ok(Ok(of_agent(agent, None)));
            }
            if !self.agents.has_looked() {
                return Ok(Err(LOOKING.to_owned()));
            }
        }
        Ok(Err(
            "Sign in to Claude or Codex on this computer, or add a model first.".to_owned(),
        ))
    }
}

#[async_trait]
impl TurnProduct for BokiSeat {
    fn main_uses_task_tools(&self, _place: &TurnPlace) -> bool {
        true
    }

    /// Phones read what the main conversation answers, and nothing of Code may get there.
    fn main_hears_of(&self, thread: &ThreadId) -> bool {
        !crate::managed::owns(thread.as_str())
    }

    async fn lead_answer(
        &self,
        ended: byok_bot_collaboration::store::Ended<'_>,
        made: &[byok_bot_collaboration::rules::Row],
    ) -> Result<byok_bot_collaboration::store::LeadAnswer, StoreError> {
        use byok_wire::v10::terminal::Complete;
        let Some(Payload::TaskComplete(payload)) = ended.step.said else {
            return Ok(byok_bot_collaboration::store::LeadAnswer::EvidenceOnly);
        };
        let Complete::Plain(completion) = &**payload else {
            return Ok(byok_bot_collaboration::store::LeadAnswer::EvidenceOnly);
        };
        let answer = completion
            .final_message
            .as_ref()
            .unwrap_or(&completion.summary);
        self.board
            .lead_answer(
                &ended.turn.root,
                ended.bot.id(),
                answer,
                made,
                ended.step.now,
            )
            .await
            .map_err(|e| StoreError::Backend(e.into()))
    }

    async fn place(&self, _tenant: &TenantId, thread: &BotThread) -> Result<Placed, StoreError> {
        let Some(device) = self.installation() else {
            return Ok(Placed::Nowhere {
                reason: "Personal Host device is not paired yet.".to_owned(),
                basis: Vec::new(),
            });
        };
        let auth = self
            .board
            .load_auth_for_caller(&self.board.tenant, thread.bot())
            .await
            .map_err(|e| StoreError::Backend(e.into()))?;
        let mut ids = Vec::new();
        let mut actions = Vec::new();
        if !thread.is_main() {
            ids.push(ToolsetId::new(report_tools::ID).expect("report toolset id"));
            actions.extend([
                report_tools::CREATE.to_owned(),
                report_tools::PATCH.to_owned(),
            ]);
        }
        if !auth.authorized_scopes.is_empty() {
            ids.push(toolset_id());
        }
        let next = thread.next().filter(|_| thread.is_main());
        let lead = if let Some(q) = next
            && thread.provider().is_none()
        {
            self.board
                .lead_model(thread.bot(), &q.root)
                .await
                .map_err(|e| StoreError::Backend(e.into()))?
        } else {
            None
        };
        let (preferred, mut basis, brief, chosen) = if let Some((profile, checks)) = lead {
            let effort = profile
                .low_effort
                .then(|| ReasoningEffort::new("low").expect("known effort"));
            (Some(profile.provider), checks, effort, None)
        } else {
            let (preferred, chosen, checks) = self
                .board
                .model_and_basis(
                    thread.bot(),
                    thread.is_main(),
                    next.map(|q| (&q.turn, &q.root)),
                )
                .await
                .map_err(|e| StoreError::Backend(e.into()))?;
            (preferred, checks, None, chosen)
        };
        if let Some(selected) = self
            .board
            .tool_choices(thread.bot())
            .await
            .map_err(|e| StoreError::Backend(e.into()))?
        {
            basis.push(byok_store::runs::RowCheck {
                area: board::TOOLS.into(),
                key: thread.bot().to_string(),
                revision: selected.revision,
            });
            for (id, url) in selected.value {
                if id == outlook::ID {
                    if outlook::enabled(&self.keys, &url) {
                        ids.push(ToolsetId::new(outlook::ID).expect("reserved Outlook id"));
                        actions.push(outlook::DRAFT.to_owned());
                    }
                    continue;
                }
                let server = self
                    .remote_mcp
                    .get_server(&id)
                    .map_err(|e| StoreError::Backend(e.into()))?;
                if !server.is_some_and(|v| v.url == url) {
                    return Ok(Placed::Nowhere {
                        reason: "One of this bot’s tools changed. Look at Settings › Tools."
                            .to_owned(),
                        basis,
                    });
                }
                ids.push(ToolsetId::new(id).map_err(|e| StoreError::Backend(e.into()))?);
            }
        }
        if crate::managed::owns(thread.id().as_str()) {
            // Managed code uses local file tools only. It must not post to BBS or create
            // a report that would be visible on a paired phone.
            ids.clear();
            actions.clear();
        }
        let toolsets = if ids.is_empty() {
            None
        } else {
            Some(UniqueList::new(ids).map_err(|e| StoreError::Backend(e.into()))?)
        };
        let wanted = thread.provider().or(preferred.as_deref());
        let seat = match self.seat(wanted)? {
            Ok(seat) => seat,
            Err(reason) => return Ok(Placed::Nowhere { reason, basis }),
        };
        // Whoever opened the thread with a model of its own has not chosen this for it.
        let chosen =
            chosen.filter(|it| thread.provider().is_none() && it.provider == seat.provider);
        let effort = match chosen.map(|it| seat.effort(&it.level)).transpose() {
            Ok(effort) => effort.or(brief.filter(|_| seat.effort)),
            Err(reason) => return Ok(Placed::Nowhere { reason, basis }),
        };
        let (account, wire_account) = match self.resolve_account_for_runtime(&seat.runtime, thread)
        {
            Ok(pair) => pair,
            Err(reason) => return Ok(Placed::Nowhere { reason, basis }),
        };
        let target = HarnessTarget {
            harness_id: HarnessId::new(&seat.runtime)
                .map_err(|err| StoreError::Backend(Box::new(err)))?,
            selection: seat.selection,
            effort,
            service_tier: None,
            service_tier_fallback: None,
            account: wire_account,
        };
        let target = Checked::new(target).map_err(|err| StoreError::Backend(Box::new(err)))?;
        Ok(Placed::At(Box::new(TurnPlace {
            device,
            device_limit: DeviceLimit::new(crate::managed::AGENTS_MAX + 1)
                .expect("at least one agent and a main thread"),
            provider: seat.provider,
            brain: seat.runtime,
            account,
            can_resume: seat.can_resume,
            target: ExecutionTarget::Harness(target),
            toolsets,
            skills: self.pinned_skills(),
            // The sessions of main conversations under "1" were told of Code runs, and a session
            // sends the model all that it was told.
            tools_version: if thread.is_main() { "2" } else { "1" }.to_owned(),
            actions,
            egress: default_egress_policy(),
            limits: Limits::DEFAULT,
            wait: TURN_WAIT_MS,
            basis,
        })))
    }

    async fn choice(&self, _tenant: &TenantId, bot: &BotId) -> Result<SeatChoice, StoreError> {
        let profiles = self.ready_profiles()?.into_iter().map(|p| BotModel {
            id: p.binding.profile_ref.as_str().to_owned(),
            note: Some(p.provider.model),
        });
        // The bot opens tasks with any of these, so it gets no agent that the owner has not let work.
        let preferred = self.preferred(bot).await?;
        let task = self
            .board
            .task_model(bot)
            .await
            .map_err(|e| StoreError::Backend(e.into()))?
            .and_then(|v| v.value);
        let named = |choice: &Option<String>, agent: &LocalAgent| {
            let choice = choice.as_deref().and_then(LocalAgent::chosen);
            choice.is_some_and(|choice| choice.agent == agent.id)
        };
        let unchosen = self.prefers_local_agent && !self.has_profiles()?;
        let agents = self.agents.list().into_iter().filter(|agent| {
            let is_let = agent.allowed || named(&preferred, agent) || named(&task, agent);
            agent.refusal().is_none() && (is_let || unchosen && !agent.never_asks)
        });
        // The agent as its user has set it, and the models of it that the owner chose here.
        let agents = agents.flat_map(|agent| {
            let own = [&preferred, &task].into_iter().flatten().filter(|choice| {
                LocalAgent::chosen(choice).is_some_and(|choice| {
                    choice.agent == agent.id && choice.model.is_none_or(|m| agent.offers(m))
                })
            });
            let ids: BTreeSet<_> = own.cloned().chain([agent.choice()]).collect();
            ids.into_iter().map(move |id| BotModel {
                id,
                note: agent.version.clone(),
            })
        });
        // open_thread requires an explicit provider. A pinned executor must also
        // constrain the choices offered to the coordinator, including after revocation.
        let models = profiles
            .chain(agents)
            .filter(|model| task.as_ref().is_none_or(|id| id == &model.id))
            .collect();
        let accounts = outlook::account(&self.board, &self.keys, bot)
            .await
            .into_iter()
            .collect();
        Ok(SeatChoice {
            models,
            accounts,
            ..SeatChoice::default()
        })
    }
}

fn default_egress_policy() -> EgressPolicy {
    let raw = json!({
        "instruction": "policy-template",
        "agentRef": { "agentId": "boki", "profileRevision": "1" },
        "session": { "mode": "fresh" },
        "target": {
            "lane": "harness",
            "harnessId": DEFAULT_HARNESS_ID,
            "selection": { "mode": "device-default" },
        },
        "egressPolicy": {
            "policyRevision": "default-v1",
            "activity": {
                "delivery": "latest-value",
                "maxCoalesceMs": 250,
                "maxEventBytes": 262_144,
            },
            "reliable": {
                "maxPendingEventsPerAgent": 256,
                "maxPendingBytesPerAgent": 4_194_304,
                "maxPendingBytesPerTenant": 16_777_216,
            },
            "transfers": {
                "workspace": "disabled",
                "transcript": "disabled",
                "artifact": "disabled",
            },
        },
    });
    let Payload::TaskOffer(offer) = Payload::decode(MessageType::TaskOffer, &raw.to_string())
        .expect("static egress policy template satisfies wire v10 schema")
    else {
        unreachable!("TaskOffer decode always yields Payload::TaskOffer");
    };
    offer
        .terms()
        .egress_policy
        .clone()
        .expect("static egress policy template includes egressPolicy")
}

#[derive(Default)]
struct LiveCache {
    steps: Vec<HostLiveStepSnapshot>,
    todos_by_turn: BTreeMap<String, Vec<HostTodoSnapshot>>,
    revision: u64,
}

impl LiveCache {
    fn push_step(&mut self, turn_id: &str, summary: String, detail: Option<String>) -> u64 {
        let seq = self.steps.last().map_or(1, |s| s.seq.saturating_add(1));
        self.steps.push(HostLiveStepSnapshot {
            seq,
            turn_id: turn_id.to_owned(),
            summary,
            detail,
        });
        if self.steps.len() > MAX_LIVE_STEPS {
            let excess = self.steps.len() - MAX_LIVE_STEPS;
            self.steps.drain(0..excess);
        }
        self.bump_revision()
    }

    fn set_todos(&mut self, turn_id: &str, todos: Vec<HostTodoSnapshot>) -> u64 {
        if todos.is_empty() {
            self.todos_by_turn.remove(turn_id);
        } else {
            self.todos_by_turn.insert(turn_id.to_owned(), todos);
        }
        self.bump_revision()
    }

    fn bump_revision(&mut self) -> u64 {
        self.revision = self.revision.saturating_add(1);
        self.revision
    }
}

pub(crate) struct HostProgress {
    pub steps: Vec<HostLiveStepSnapshot>,
    pub todos: BTreeMap<String, Vec<HostTodoSnapshot>>,
}
struct ProjectedThread {
    info: board::ThreadInfo,
    bot: String,
    id: String,
    title: String,
    subtitle: String,
    is_main: bool,
    status_slug: String,
    needs_you_reason: Option<String>,
    review_seq: u64,
    unread: bool,
    active_turn_id: Option<String>,
    runtime_label: String,
    tool_gate_supported: bool,
    at_ms: u64,
    cancellable_turn: Option<String>,
}

struct ProjectedMessage {
    key: String,
    thread_id: String,
    request_key: Option<String>,
    turn_id: Option<String>,
    author_kind: String,
    text: String,
    delivery_note: Option<String>,
    at_ms: u64,
    coalesced: bool,
}

struct ProjectedWorkspace {
    agents: Vec<Agent>,
    threads: Vec<ProjectedThread>,
    messages: Vec<ProjectedMessage>,
    approvals: Vec<HostApprovalSnapshot>,
}

type ApprovalHook = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// `RemoteBridgeHandler` projecting validated `PHONE_REMOTE_METHODS` calls directly onto the
/// in-process `byok_host::http::App` and authoritative SQLite `Turns`/`Views` state under
/// `PhoneCommitCoordinator` fencing.
pub struct HostRemoteHandler {
    admission: Arc<tokio::sync::RwLock<()>>,
    app: App,
    turns: Turns,
    views: Views,
    tenant: TenantId,
    board: ChannelsStore,
    owner_id: PersonId,
    main_thread_id: ThreadId,
    default_harness_id: String,
    host_approves: bool,
    active_run: Mutex<Option<RunId>>,
    approval_hook: Mutex<Option<ApprovalHook>>,
    live_cache: Mutex<LiveCache>,
    wake_tx: Arc<Notify>,
    changes_tx: watch::Sender<u64>,
    workspace_tx: watch::Sender<u64>,
    progress_tx: watch::Sender<u64>,
    events: Mutex<Option<RemoteEventSender>>,
    seq_counter: AtomicU64,
}

impl std::fmt::Debug for HostRemoteHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostRemoteHandler")
            .field("tenant", &self.tenant)
            .finish_non_exhaustive()
    }
}

impl HostRemoteHandler {
    #[allow(clippy::too_many_arguments)]
    fn new(
        app: App,
        turns: Turns,
        views: Views,
        tenant: TenantId,
        board: ChannelsStore,
        owner_id: PersonId,
        main_thread_id: ThreadId,
        default_harness_id: String,
        host_approves: bool,
        wake_tx: Arc<Notify>,
    ) -> Self {
        let (changes_tx, _) = watch::channel(0u64);
        Self {
            app,
            turns,
            views,
            tenant,
            board,
            owner_id,
            main_thread_id,
            default_harness_id,
            host_approves,
            admission: Arc::default(),
            active_run: Mutex::new(None),
            approval_hook: Mutex::new(None),
            live_cache: Mutex::new(LiveCache::default()),
            wake_tx,
            changes_tx,
            workspace_tx: watch::channel(0).0,
            progress_tx: watch::channel(0).0,
            events: Mutex::new(None),
            seq_counter: AtomicU64::new(0),
        }
    }

    pub(crate) fn set_event_sender(&self, sender: RemoteEventSender) {
        if let Ok(mut guard) = self.events.lock() {
            *guard = Some(sender);
        }
    }

    /// Subscribes to monotonic revisions emitted on Host state and live progress changes.
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changes_tx.subscribe()
    }

    /// Sets the run projected into `status` / `activity.cards` views during standalone
    /// `Runs::submit` protocol tests when `RuntimeSource::Disabled`.
    pub fn set_active_run(&self, run: Option<RunId>) {
        if let Ok(mut guard) = self.active_run.lock() {
            *guard = run;
        }
    }

    /// Installs an optional async synchronization hook invoked inside the approval write critical
    /// section (used by deterministic linearization tests).
    pub fn set_approval_hook(&self, hook: Option<ApprovalHook>) {
        if let Ok(mut guard) = self.approval_hook.lock() {
            *guard = hook;
        }
    }

    fn current_run(&self) -> Option<RunId> {
        self.active_run.lock().ok().and_then(|g| g.clone())
    }

    fn alloc_id(&self, prefix: &str, now_ms: u64) -> String {
        let seq = self.seq_counter.fetch_add(1, Ordering::Relaxed) + 1;
        let mut entropy = [0u8; 4];
        let _ = getrandom::fill(&mut entropy);
        let tag = u32::from_le_bytes(entropy);
        format!("{prefix}-{now_ms}-{seq}-{tag:08x}")
    }

    fn bump_and_notify(&self) {
        let rev = self
            .live_cache
            .lock()
            .ok()
            .map(|mut cache| cache.bump_revision());
        if let Some(rev) = rev {
            self.workspace_tx.send_replace(rev);
            self.notify_changed(rev);
        }
    }

    pub(crate) fn workspace_events(&self) -> watch::Receiver<u64> {
        self.workspace_tx.subscribe()
    }
    pub(crate) fn progress_events(&self) -> watch::Receiver<u64> {
        self.progress_tx.subscribe()
    }
    pub(crate) fn progress(&self) -> HostProgress {
        let cache = self.live_cache.lock().expect("progress cache");
        HostProgress {
            steps: cache.steps.clone(),
            todos: cache.todos_by_turn.clone(),
        }
    }

    fn notify_changed(&self, rev: u64) {
        let _ = self.changes_tx.send(rev);
        if let Ok(guard) = self.events.lock()
            && let Some(sender) = guard.as_ref()
        {
            sender.send(json!({ "kind": "changed", "seq": rev }));
        }
    }

    fn record_live_step(&self, turn_id: &str, summary: String, detail: Option<String>) {
        let rev = self
            .live_cache
            .lock()
            .ok()
            .map(|mut cache| cache.push_step(turn_id, summary, detail));
        if let Some(rev) = rev {
            self.progress_tx.send_replace(rev);
            self.notify_changed(rev);
        }
    }

    fn record_todos(&self, turn_id: &str, todos: Vec<HostTodoSnapshot>) {
        let rev = self
            .live_cache
            .lock()
            .ok()
            .map(|mut cache| cache.set_todos(turn_id, todos));
        if let Some(rev) = rev {
            self.progress_tx.send_replace(rev);
            self.notify_changed(rev);
        }
    }

    async fn load_bot_and_threads(
        &self,
        now: u64,
    ) -> Result<(Vec<Agent>, Vec<ThreadView>), StoreError> {
        let mut agents = vec![];
        let mut threads = vec![];
        let mut after = None;
        loop {
            let page = self
                .views
                .bots(&self.tenant, &self.owner_id, now, after.as_ref(), PAGE_MAX)
                .await
                .map_err(StoreError::from)?;
            for v in page.items {
                agents.push(
                    self.board
                        .agent(&v)
                        .await
                        .map_err(|e| StoreError::Backend(e.into()))?,
                );
                if v.bot.standing() == Standing::Archived {
                    continue;
                }
                threads.push(v.main);
                let mut cursor = None;
                loop {
                    let next = self
                        .views
                        .threads(
                            &self.tenant,
                            &self.owner_id,
                            (v.bot.id(), Listed::All),
                            cursor.as_ref(),
                            PAGE_MAX,
                        )
                        .await
                        .map_err(StoreError::from)?;
                    threads.extend(next.items);
                    cursor = next.next;
                    if cursor.is_none() {
                        break;
                    }
                }
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        Ok((agents, threads))
    }

    async fn load_all_turns(&self, thread_id: &ThreadId) -> Result<Vec<TurnView>, StoreError> {
        let mut out = Vec::new();
        let mut cursor = Which::After(0);
        loop {
            let page = self
                .views
                .turns(&self.tenant, &self.owner_id, thread_id, cursor, PAGE_MAX)
                .await
                .map_err(StoreError::from)?;
            out.extend(page.items);
            match page.next {
                Some(next) => cursor = next,
                None => break,
            }
        }
        Ok(out)
    }

    async fn project_workspace(
        &self,
        include_messages: bool,
        desktop: bool,
    ) -> Result<ProjectedWorkspace, StoreError> {
        let now_ms = self.app.environment.now();
        let (agents, thread_views) = self.load_bot_and_threads(now_ms).await?;
        let mut threads = Vec::with_capacity(thread_views.len());
        let mut messages = Vec::new();
        let mut approvals = Vec::new();

        for tv in thread_views {
            let thread = &tv.thread;
            let tid_str = thread.id().as_str().to_owned();
            if !desktop && crate::managed::owns(&tid_str) {
                continue;
            }
            let is_main = thread.is_main();
            let bot_name = &agents
                .iter()
                .find(|a| a.id == thread.bot().as_str())
                .expect("projected bot")
                .name;

            let pending = match thread.running() {
                Some(running) => {
                    self.app
                        .runs
                        .pending_approval(&self.tenant, &running.run)
                        .await?
                }
                None => None,
            };

            if let (Some(running), Some(pa)) = (thread.running(), pending.as_ref()) {
                approvals.push(approval_snapshot(
                    &tid_str,
                    pa,
                    running.turn.as_str(),
                    bot_name,
                    thread.bot().as_str(),
                    running.setup.brain == self.default_harness_id,
                ));
            }

            let live = BotLive {
                approval: pending.as_ref().map(|pa| pa.approval_id.to_string()),
                ..BotLive::default()
            };
            let status = thread.status(&live);
            let (status_slug, needs_you_reason, cancellable_turn) =
                map_thread_status(&status, thread);
            let block = thread.next().and_then(|q| q.block.as_ref());
            let subtitle = block
                .map(format_block_reason)
                .unwrap_or_else(|| format_status_subtitle(&status, tv.words.as_deref()));
            let active_turn_id = thread
                .running()
                .map(|r| r.turn.as_str().to_owned())
                .or_else(|| thread.next().map(|q| q.turn.as_str().to_owned()));
            let runtime_label = thread
                .running()
                .map(|r| r.setup.brain.clone())
                .unwrap_or_else(|| self.default_harness_id.clone());

            threads.push(ProjectedThread {
                info: board::ThreadInfo {
                    title: thread.title().as_str().to_owned(),
                    open: thread.is_open(),
                    model: thread.provider().map(str::to_owned),
                    last: thread.last().map(|v| v.turn.clone()),
                    review: thread.review(&live).map(|r| r.result),
                },
                bot: thread.bot().to_string(),
                id: tid_str.clone(),
                title: if agents.len() > 1 {
                    if is_main {
                        bot_name.to_string()
                    } else {
                        format!("{} · {}", bot_name, thread.title().as_str())
                    }
                } else {
                    thread.title().as_str().to_owned()
                },
                subtitle,
                is_main,
                status_slug: status_slug.to_owned(),
                needs_you_reason: needs_you_reason.map(str::to_owned),
                review_seq: 0,
                unread: thread.unread(),
                active_turn_id,
                runtime_label,
                tool_gate_supported: self.host_approves,
                at_ms: thread.moved_at(),
                cancellable_turn,
            });

            if include_messages {
                let turns = self.load_all_turns(thread.id()).await?;
                for turn_view in turns {
                    project_turn_messages(&tid_str, &turn_view, &mut messages);
                }
                if let Some(queued) = thread.next()
                    && let Some(block) = queued.block.as_ref()
                {
                    messages.push(ProjectedMessage {
                        key: format!("block-{}", queued.turn),
                        thread_id: tid_str,
                        request_key: None,
                        turn_id: Some(queued.turn.as_str().to_owned()),
                        author_kind: "system".to_owned(),
                        text: format_block_reason(block),
                        delivery_note: Some("Blocked".to_owned()),
                        at_ms: queued.since,
                        coalesced: false,
                    });
                }
            }
        }

        if approvals.is_empty() {
            approvals = self.standalone_approvals().await?;
        }

        Ok(ProjectedWorkspace {
            agents,
            threads,
            messages,
            approvals,
        })
    }

    async fn standalone_approvals(&self) -> Result<Vec<HostApprovalSnapshot>, StoreError> {
        let Some(run) = self.current_run() else {
            return Ok(Vec::new());
        };
        let Some(pa) = self.app.runs.pending_approval(&self.tenant, &run).await? else {
            return Ok(Vec::new());
        };
        Ok(vec![approval_snapshot(
            self.main_thread_id.as_str(),
            &pa,
            run.as_str(),
            "Boki",
            DEFAULT_BOT_ID,
            false,
        )])
    }

    async fn collect_bound_approvals(&self) -> Result<Vec<HostApprovalSnapshot>, StoreError> {
        Ok(self.project_workspace(false, false).await?.approvals)
    }

    fn build_activity_card_json(item: &HostApprovalSnapshot) -> Value {
        let summary_text = format!("{} · {}", item.actor, item.target);
        let active_tool = item.tool_name.as_deref().unwrap_or("tool_gate").to_owned();
        json!({
            "taskId": item.attempt_id,
            "botId": item.bot_id,
            "turnId": item.turn_id,
            "timeline": Value::Null,
            "approvals": {
                "taskId": item.attempt_id,
                "dropped": 0,
                "items": [{
                    "kind": "approval",
                    "approvalId": item.approval_id,
                    "lifecycle": "approval-requested",
                    "status": "pending",
                    "correlation": "paired",
                    "firstRevision": 1,
                    "summary": summary_text,
                }],
            },
            "summary": {
                "tools": 1,
                "activeTool": active_tool,
                "failures": 0,
                "pendingApprovals": 1,
            },
        })
    }

    fn build_board_view_json(
        &self,
        ws: &ProjectedWorkspace,
        requested_thread: Option<&str>,
    ) -> Value {
        let approval_by_thread: HashMap<&str, &HostApprovalSnapshot> = ws
            .approvals
            .iter()
            .map(|a| (a.thread_id.as_str(), a))
            .collect();

        let mut grouped: BTreeMap<&'static str, Vec<Value>> = BTreeMap::new();
        for status in [
            "needs_you",
            "working",
            "ready_for_review",
            "waiting",
            "idle",
            "resolved",
        ] {
            grouped.insert(status, Vec::new());
        }

        let mut needs_you_count = 0usize;
        let mut busy = false;
        let mut thread_summaries: Vec<(String, Value)> = Vec::new();
        let mut cancellable_by_thread: HashMap<String, Vec<String>> = HashMap::new();

        for t in &ws.threads {
            let pending = approval_by_thread.get(t.id.as_str()).copied();
            let projected_status: &'static str = match t.status_slug.as_str() {
                "needs_you" | "failed" | "blocked" => "needs_you",
                "working" => "working",
                "ready_for_review" => "ready_for_review",
                "waiting" => "waiting",
                "resolved" => "resolved",
                _ => "idle",
            };
            if projected_status == "needs_you" {
                needs_you_count += 1;
            }
            if matches!(projected_status, "working" | "needs_you") {
                busy = true;
            }
            let thread_approvals = match pending {
                Some(a) => vec![json!({
                    "taskId": a.attempt_id,
                    "approvalId": a.approval_id,
                    "undoability": "unknown",
                    "summary": format!("{} · {}", a.actor, a.target),
                })],
                None => Vec::new(),
            };
            let mut summary = json!({
                "id": t.id,
                "botId": t.bot,
                "origin": if t.is_main { "main" } else { "owner" },
                "title": t.title,
                "state": if t.status_slug == "resolved" { "closed" } else { "open" },
                "status": projected_status,
                "at": t.at_ms,
                "note": t.subtitle,
                "reviewSeq": t.review_seq,
                "approvals": thread_approvals,
            });
            if t.unread
                && let Some(obj) = summary.as_object_mut()
            {
                obj.insert("unread".to_owned(), json!(true));
            }
            if let Some(bucket) = grouped.get_mut(projected_status) {
                bucket.push(summary.clone());
            }
            if let Some(turn) = t.cancellable_turn.as_ref() {
                cancellable_by_thread.insert(t.id.clone(), vec![turn.clone()]);
            }
            thread_summaries.push((t.id.clone(), summary));
        }

        let groups: Vec<Value> = [
            "needs_you",
            "working",
            "ready_for_review",
            "waiting",
            "idle",
            "resolved",
        ]
        .into_iter()
        .filter_map(|status| {
            let bucket = grouped.remove(status)?;
            if bucket.is_empty() {
                return None;
            }
            let total = bucket.len();
            Some(json!({ "status": status, "threads": bucket, "total": total }))
        })
        .collect();

        let selected_id = requested_thread
            .filter(|id| thread_summaries.iter().any(|(tid, _)| tid == id))
            .map(str::to_owned)
            .or_else(|| thread_summaries.first().map(|(tid, _)| tid.clone()));

        let mut board = json!({
            "bots": ws.agents.iter().filter(|a|a.standing!=Standing::Archived).map(|a|json!({
                "id":a.id,"name":a.name,"role":"assistant","persona":"Personal agent","model":"byok-profile","archived":false,
                "state":if ws.threads.iter().any(|t|t.bot==a.id && t.active_turn_id.is_some()){"working"}else{"idle"},
                "pendingApprovals":ws.approvals.iter().filter(|p|p.bot_id==a.id).count(),"mainThreadId":a.main
            })).collect::<Vec<_>>(),
            "roles": [{ "id": "assistant" }],
            "models": [],
            "providerLabels": [],
            "groups": groups,
            "needsYou": needs_you_count,
            "busy": busy,
            "deviceName": "Boki Desktop",
        });

        if let Some(tid) = selected_id
            && let Some((_, summary)) = thread_summaries.into_iter().find(|(id, _)| id == &tid)
        {
            let items: Vec<Value> = ws
                .messages
                .iter()
                .filter(|m| m.thread_id == tid)
                .map(|m| {
                    if m.author_kind == "owner" {
                        json!({
                            "kind": "input",
                            "key": m.key,
                            "text": m.text,
                            "at": m.at_ms,
                            "folded": false,
                            "forwardable": false,
                            "reactions": [],
                        })
                    } else {
                        json!({
                            "kind": "reply",
                            "key": m.key,
                            "text": m.text,
                            "at": m.at_ms,
                            "folded": false,
                            "forwardable": false,
                        })
                    }
                })
                .collect();
            let cancellable = cancellable_by_thread.remove(&tid).unwrap_or_default();
            if let Some(obj) = board.as_object_mut() {
                obj.insert(
                    "thread".to_owned(),
                    json!({
                        "botId": summary["botId"],
                        "threadId": tid,
                        "thread": summary,
                        "items": items,
                        "artifacts": [],
                        "cancellable": cancellable,
                        "forwardTargets": [],
                    }),
                );
            }
        }

        board
    }

    async fn submit_owner_message_inner(
        &self,
        thread_id: &str,
        request_key: &str,
        message_key: Option<&str>,
        text: &str,
        now_ms: u64,
        code: Option<&board::CodeNews>,
    ) -> Result<String, BridgeError> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(BridgeError::InvalidInput("empty message".to_owned()));
        }
        let thread = ThreadId::new(thread_id).map_err(|e| {
            BridgeError::InvalidInput(format!("invalid thread id `{thread_id}`: {e}"))
        })?;
        let candidate_id = self.alloc_id("turn", now_ms);
        let new = BotTurnId::new(candidate_id)
            .map_err(|e| BridgeError::InvalidInput(format!("invalid turn id: {e}")))?;
        let msg_id = message_key
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.alloc_id("msg", now_ms));
        let digest = format!("len:{}:{text}", text.len());
        let coalesce = Coalesce::new(
            Coalesce::WINDOW_MS,
            Coalesce::MAX_MESSAGES,
            Coalesce::MAX_BYTES,
            TURN_CONTEXT_BYTES,
        )
        .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        let tv = self
            .views
            .thread(&self.tenant, &self.owner_id, &thread)
            .await?;
        let _profile = self.board.profile_lock.lock().await;
        self.board
            .prepare_profile(&self.turns, &self.owner_id, tv.thread.bot(), false)
            .await
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        let mut delta = self
            .board
            .prepare_chief_delta(tv.thread.bot(), tv.thread.is_main(), &new, now_ms)
            .await
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        if let Some(news) = code
            && self.board.may_hear(news).await
        {
            delta.quoted.push(news.block.clone());
        }
        let message = BotMessage {
            id: msg_id,
            text: text.to_owned(),
            quoted: delta.quoted,
            images: vec![],
            received_at: now_ms,
        };
        let request = BotStoreRequest {
            key: request_key.to_owned(),
            digest: format!("{thread}/{digest}"),
        };
        let reply = if delta.changes.is_empty() {
            self.turns
                .say(
                    &self.tenant,
                    &self.owner_id,
                    Said {
                        thread,
                        new,
                        message,
                        request,
                        coalesce,
                    },
                    now_ms,
                )
                .await?
        } else {
            self.turns
                .command(
                    &self.tenant,
                    &self.owner_id,
                    &BotCall {
                        request: Some(request),
                        basis: delta.basis,
                        beside: delta.changes,
                        intent: Intent::Send {
                            thread,
                            new,
                            sender: self.owner_id.to_string(),
                            audience: Audience::DirectOwner,
                            message,
                            coalesce: None,
                        },
                    },
                    now_ms,
                )
                .await?
        };
        let BotReply::Turn(settled_turn) = reply else {
            return Err(BridgeError::Bootstrap("unexpected bot reply".to_owned()));
        };
        self.wake_tx.notify_one();
        self.bump_and_notify();
        Ok(settled_turn.as_str().to_owned())
    }

    async fn cancel_turn_inner(
        &self,
        thread_id: &str,
        turn_id: Option<&str>,
    ) -> Result<(Option<String>, &'static str), BridgeError> {
        let thread = ThreadId::new(thread_id).map_err(|e| {
            BridgeError::InvalidInput(format!("invalid thread id `{thread_id}`: {e}"))
        })?;
        let tv = self
            .views
            .thread(&self.tenant, &self.owner_id, &thread)
            .await?;
        let target_turn = match turn_id {
            Some(raw) => BotTurnId::new(raw)
                .map_err(|e| BridgeError::InvalidInput(format!("invalid turn id `{raw}`: {e}")))?,
            None => match tv
                .thread
                .running()
                .map(|r| r.turn.clone())
                .or_else(|| tv.thread.next().map(|q| q.turn.clone()))
            {
                Some(t) => t,
                None => return Ok((None, "already_settled")),
            },
        };
        let turn_label = target_turn.as_str().to_owned();
        let now_ms = self.app.environment.now();
        let call = BotCall::of_host(Intent::CancelTurn {
            thread,
            turn: target_turn,
        });
        match self
            .turns
            .command(&self.tenant, &self.owner_id, &call, now_ms)
            .await
        {
            Ok(_) => {
                self.wake_tx.notify_one();
                self.bump_and_notify();
                Ok((Some(turn_label), "cancelled"))
            }
            Err(BotStoreError::Refused(_)) => Ok((Some(turn_label), "already_settled")),
            Err(err) => Err(BridgeError::Collaboration(err)),
        }
    }
}

fn approval_snapshot(
    thread_id: &str,
    pa: &PendingApproval,
    turn_id: &str,
    actor: &str,
    bot_id: &str,
    may_always_allow: bool,
) -> HostApprovalSnapshot {
    let target = match &pa.request {
        AwaitApproval::Plain(plain) => plain.summary.clone(),
        AwaitApproval::Sealed(_) => "A step that needs your OK".to_owned(),
    };
    HostApprovalSnapshot {
        bot_id: bot_id.into(),
        thread_id: thread_id.to_owned(),
        approval_id: pa.approval_id.to_string(),
        attempt_id: pa.attempt.as_str().to_owned(),
        turn_id: turn_id.to_owned(),
        actor: actor.to_owned(),
        target,
        impact: String::new(),
        tool_name: None,
        may_always_allow: may_always_allow && !crate::managed::owns(thread_id),
    }
}

fn map_thread_status(
    status: &Status,
    thread: &BotThread,
) -> (&'static str, Option<&'static str>, Option<String>) {
    match status {
        Status::Resolved { .. } => ("resolved", None, None),
        Status::NeedsYou(Need::Question { .. }) => ("needs_you", Some("question"), None),
        Status::NeedsYou(Need::Card { .. }) => ("needs_you", Some("card"), None),
        Status::NeedsYou(Need::Approval { .. }) => (
            "needs_you",
            Some("tool_approval"),
            thread.running().map(|r| r.turn.as_str().to_owned()),
        ),
        Status::NeedsYou(Need::Blocked { turn, .. }) => {
            ("blocked", None, Some(turn.as_str().to_owned()))
        }
        Status::NeedsYou(Need::Quota(_)) => ("blocked", None, None),
        Status::NeedsYou(Need::Failed { .. }) => ("failed", None, None),
        Status::Working { turn } => ("working", None, Some(turn.as_str().to_owned())),
        Status::Acting { .. } => ("working", None, None),
        Status::Waiting { turn, .. } => ("waiting", None, Some(turn.as_str().to_owned())),
        Status::ReadyForReview { .. } => ("ready_for_review", None, None),
        Status::Idle(_) => ("idle", None, None),
    }
}

fn format_block_reason(block: &Block) -> String {
    match block {
        Block::NoOffer { reason } => reason.clone(),
        Block::BudgetExhausted => "This took more steps than allowed.".to_owned(),
    }
}

fn format_turn_failure(failure: &TurnFailure) -> String {
    match failure {
        TurnFailure::Quota(q) => match q.resets_at.as_deref() {
            Some(at) => format!("This account’s limit is used up until {at}."),
            None => "This account’s limit is used up.".to_owned(),
        },
        TurnFailure::Declined => "Boki couldn’t take this on.".to_owned(),
        TurnFailure::Expired => "This waited too long to start.".to_owned(),
        TurnFailure::NoResult => "The result is no longer here.".to_owned(),
        TurnFailure::Run { reason, .. } => match reason.as_deref() {
            Some(r) if !r.trim().is_empty() => format!("This didn’t finish: {r}"),
            _ => "This didn’t finish.".to_owned(),
        },
    }
}

fn format_status_subtitle(status: &Status, last_words: Option<&str>) -> String {
    match status {
        Status::NeedsYou(Need::Approval { .. }) => "Tool approval required".to_owned(),
        Status::NeedsYou(Need::Question { .. }) => "Question waiting for your answer".to_owned(),
        Status::NeedsYou(Need::Card { .. }) => "Action card waiting for approval".to_owned(),
        Status::NeedsYou(Need::Blocked { block, .. }) => format_block_reason(block),
        Status::NeedsYou(Need::Quota(q)) => format_turn_failure(&TurnFailure::Quota(q.clone())),
        Status::NeedsYou(Need::Failed { failure, .. }) => format_turn_failure(failure),
        Status::Working { .. } => "Working".to_owned(),
        Status::Acting { .. } => "Running approved action".to_owned(),
        Status::Waiting { .. } => "Waiting to start".to_owned(),
        Status::ReadyForReview { .. } => "Ready for review".to_owned(),
        Status::Resolved { .. } => "Resolved".to_owned(),
        Status::Idle(Idle::Note(note)) => note.clone(),
        Status::Idle(Idle::Scheduled { .. }) => "Scheduled".to_owned(),
        Status::Idle(Idle::Quiet) => last_words
            .map(board::reply_preview)
            .unwrap_or("Ready")
            .to_owned(),
    }
}

fn project_turn_messages(thread_id: &str, turn_view: &TurnView, out: &mut Vec<ProjectedMessage>) {
    let turn_id_str = turn_view.turn.id.as_str();
    if let TurnSource::Owner { messages, .. } = &turn_view.turn.source {
        let coalesced = messages.len() > 1;
        for msg in messages {
            let delivery_note = if coalesced {
                Some(format!("Coalesced into {turn_id_str}"))
            } else {
                Some(format!("Turn {turn_id_str}"))
            };
            out.push(ProjectedMessage {
                key: msg.id.clone(),
                thread_id: thread_id.to_owned(),
                request_key: None,
                turn_id: Some(turn_id_str.to_owned()),
                author_kind: "owner".to_owned(),
                text: msg.text.clone(),
                delivery_note,
                at_ms: msg.received_at,
                coalesced,
            });
        }
    }
    let answer_text = turn_view
        .answer
        .as_ref()
        .map(|a| a.text.as_str())
        .filter(|t| !t.trim().is_empty());
    if let Some(text) = answer_text {
        let at_ms = turn_view.end.as_ref().map_or(0, |e| e.at);
        out.push(ProjectedMessage {
            key: format!("answer-{turn_id_str}"),
            thread_id: thread_id.to_owned(),
            request_key: None,
            turn_id: Some(turn_id_str.to_owned()),
            author_kind: "assistant".to_owned(),
            text: text.to_owned(),
            delivery_note: None,
            at_ms,
            coalesced: false,
        });
    } else if let Some(end) = turn_view.end.as_ref()
        && let Ending::Failed { failure } = &end.ending
    {
        out.push(ProjectedMessage {
            key: format!("fail-{turn_id_str}"),
            thread_id: thread_id.to_owned(),
            request_key: None,
            turn_id: Some(turn_id_str.to_owned()),
            author_kind: "system".to_owned(),
            text: format_turn_failure(failure),
            delivery_note: Some("Failed".to_owned()),
            at_ms: end.at,
            coalesced: false,
        });
    }
}

impl RemoteBridgeHandler for HostRemoteHandler {
    fn call<'a>(
        &'a self,
        _phone_id: &'a PhoneId,
        method: PhoneRemoteMethod,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = RemoteRpcResult> + Send + 'a>> {
        Box::pin(async move {
            let _permit = if method.requires_commit_fence() {
                Some(
                    self.admission
                        .try_read()
                        .map_err(|_| RemoteRpcError::new("maintenance"))?,
                )
            } else {
                None
            };
            if params
                .get("threadId")
                .and_then(Value::as_str)
                .is_some_and(crate::managed::owns)
            {
                return Err(RemoteRpcError::new("not_found"));
            }
            match method {
                PhoneRemoteMethod::Status => {
                    let ws = self
                        .project_workspace(false, false)
                        .await
                        .map_err(|_| RemoteRpcError::new("store_unavailable"))?;
                    let active_work = ws
                        .threads
                        .iter()
                        .filter(|t| matches!(t.status_slug.as_str(), "working" | "needs_you"))
                        .count()
                        .max(ws.approvals.len());
                    Ok(json!({
                        "state": "running",
                        "pid": std::process::id(),
                        "activeWork": active_work,
                    }))
                }
                PhoneRemoteMethod::BoardView => {
                    let ws = self
                        .project_workspace(true, false)
                        .await
                        .map_err(|_| RemoteRpcError::new("store_unavailable"))?;
                    let requested_thread = params.get("threadId").and_then(Value::as_str);
                    Ok(self.build_board_view_json(&ws, requested_thread))
                }
                PhoneRemoteMethod::ActivityCards => {
                    let approvals = self
                        .collect_bound_approvals()
                        .await
                        .map_err(|_| RemoteRpcError::new("store_unavailable"))?;
                    let cards: Vec<Value> = approvals
                        .iter()
                        .map(Self::build_activity_card_json)
                        .collect();
                    Ok(Value::Array(cards))
                }
                PhoneRemoteMethod::ActivityCard => {
                    let approvals = self
                        .collect_bound_approvals()
                        .await
                        .map_err(|_| RemoteRpcError::new("store_unavailable"))?;
                    let task_id = params.get("taskId").and_then(Value::as_str);
                    if let Some(found) = task_id
                        .and_then(|id| approvals.iter().find(|a| a.attempt_id == id))
                        .or_else(|| task_id.is_none().then(|| approvals.first()).flatten())
                    {
                        Ok(Self::build_activity_card_json(found))
                    } else {
                        Ok(json!({
                            "taskId": task_id.unwrap_or("none"),
                            "timeline": Value::Null,
                            "approvals": Value::Null,
                            "summary": {
                                "tools": 0,
                                "failures": 0,
                                "pendingApprovals": 0,
                            },
                        }))
                    }
                }
                PhoneRemoteMethod::ActivityApprove | PhoneRemoteMethod::ActivityReject => {
                    if let Some(hook) = self.approval_hook.lock().ok().and_then(|g| g.clone()) {
                        hook().await;
                    }
                    let attempt_str = params
                        .get("attemptId")
                        .and_then(Value::as_str)
                        .ok_or(RemoteRpcError::new("invalid_params"))?;
                    let approval_id = params
                        .get("approvalId")
                        .and_then(Value::as_str)
                        .ok_or(RemoteRpcError::new("invalid_params"))?;
                    let attempt = AttemptId::new(attempt_str)
                        .map_err(|_| RemoteRpcError::new("invalid_params"))?;
                    let visible = self
                        .collect_bound_approvals()
                        .await
                        .map_err(|_| RemoteRpcError::new("store_unavailable"))?;
                    if !visible
                        .iter()
                        .any(|a| a.attempt_id == attempt_str && a.approval_id == approval_id)
                    {
                        return Err(RemoteRpcError::new("approval_refused"));
                    }
                    let approve = method == PhoneRemoteMethod::ActivityApprove;
                    let verdict = if approve {
                        ApprovalVerdict::Approve
                    } else {
                        let reason = params
                            .get("reason")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        ApprovalVerdict::Reject { reason }
                    };
                    let now_ms = self.app.environment.now();
                    let _outcome = self
                        .app
                        .runs
                        .decide_approval(&self.tenant, &attempt, approval_id, verdict, now_ms)
                        .await
                        .map_err(|_| RemoteRpcError::new("approval_refused"))?;
                    self.bump_and_notify();
                    // `phone_sanitize` enforces void (`null`) replies for `activity.approve`/`reject`.
                    Ok(Value::Null)
                }
                PhoneRemoteMethod::ThreadOpen => {
                    let value = |field: &str| {
                        params
                            .get(field)
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .ok_or(RemoteRpcError::new("invalid_params"))
                    };
                    if params.get("provider").is_some_and(|p| !p.is_null()) {
                        return Err(RemoteRpcError::new("invalid_params"));
                    }
                    let coordinator = Coordinator {
                        board: &self.board,
                        turns: &self.turns,
                        owner: &self.owner_id,
                        now: self.app.environment.now(),
                    };
                    let id = coordinator
                        .apply(BoardAction::OpenThread {
                            bot: value("botId")?,
                            request: value("requestId")?,
                            title: value("title")?,
                        })
                        .await
                        .map_err(|_| RemoteRpcError::new("refused"))?;
                    self.bump_and_notify();
                    Ok(json!({"threadId":id}))
                }
                PhoneRemoteMethod::ThreadSend => {
                    let thread_id = params
                        .get("threadId")
                        .and_then(Value::as_str)
                        .unwrap_or(self.main_thread_id.as_str());
                    let text = params
                        .get("text")
                        .or_else(|| params.get("message"))
                        .and_then(Value::as_str)
                        .ok_or(RemoteRpcError::new("invalid_params"))?;
                    let now_ms = self.app.environment.now();
                    let req_key = params
                        .get("requestKey")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| self.alloc_id("phone", now_ms));
                    let msg_key = params.get("messageKey").and_then(Value::as_str);
                    let turn_id = self
                        .submit_owner_message_inner(
                            thread_id, &req_key, msg_key, text, now_ms, None,
                        )
                        .await
                        .map_err(|err| match err {
                            BridgeError::InvalidInput(_) => RemoteRpcError::new("invalid_params"),
                            BridgeError::Collaboration(BotStoreError::NotFound) => {
                                RemoteRpcError::new("not_found")
                            }
                            BridgeError::Collaboration(BotStoreError::Refused(_)) => {
                                RemoteRpcError::new("refused")
                            }
                            _ => RemoteRpcError::new("store_unavailable"),
                        })?;
                    Ok(json!({ "turnId": turn_id }))
                }
                PhoneRemoteMethod::ThreadCancel => {
                    let thread_str = params
                        .get("threadId")
                        .and_then(Value::as_str)
                        .unwrap_or(self.main_thread_id.as_str());
                    let turn_id = params.get("turnId").and_then(Value::as_str);
                    match self.cancel_turn_inner(thread_str, turn_id).await {
                        Ok((Some(turn_label), result)) => {
                            Ok(json!({ "turnId": turn_label, "result": result }))
                        }
                        Ok((None, result)) => Ok(json!({ "result": result })),
                        Err(BridgeError::InvalidInput(_)) => {
                            Err(RemoteRpcError::new("invalid_params"))
                        }
                        Err(BridgeError::Collaboration(BotStoreError::NotFound)) => {
                            Err(RemoteRpcError::new("not_found"))
                        }
                        Err(_) => Err(RemoteRpcError::new("store_unavailable")),
                    }
                }
                PhoneRemoteMethod::ThreadReport => Ok(json!({
                    "rev": 1,
                    "summary": {
                        "blockCount": 0,
                        "readyBlockCount": 0,
                        "degradedBlockCount": 0,
                        "asOf": Value::Null,
                    },
                    "items": [],
                })),
                PhoneRemoteMethod::ThreadMarkViewed => {
                    let thread_str = params
                        .get("threadId")
                        .and_then(Value::as_str)
                        .unwrap_or(self.main_thread_id.as_str());
                    if let Ok(thread_id) = ThreadId::new(thread_str)
                        && let Ok(tv) = self
                            .views
                            .thread(&self.tenant, &self.owner_id, &thread_id)
                            .await
                        && let Some(last) = tv.thread.last()
                        && !last.seen
                    {
                        let now_ms = self.app.environment.now();
                        let call = BotCall::of_host(Intent::ViewThread {
                            thread: thread_id,
                            result: last.turn.clone(),
                        });
                        if self
                            .turns
                            .command(&self.tenant, &self.owner_id, &call, now_ms)
                            .await
                            .is_ok()
                        {
                            self.bump_and_notify();
                        }
                    }
                    Ok(Value::Null)
                }
                PhoneRemoteMethod::ThreadDecideCard => {
                    let card_str = params
                        .get("cardId")
                        .and_then(Value::as_str)
                        .ok_or(RemoteRpcError::new("invalid_params"))?;
                    let card_id =
                        CardId::new(card_str).map_err(|_| RemoteRpcError::new("invalid_params"))?;
                    let verdict_str = params
                        .get("verdict")
                        .and_then(Value::as_str)
                        .ok_or(RemoteRpcError::new("invalid_params"))?;
                    let verdict = match verdict_str {
                        "approve" => CardVerdict::Approve,
                        "reject" => CardVerdict::Reject,
                        // AlwaysAllow rules are desktop-only.
                        "approve_always" => return Err(RemoteRpcError::new("desktop_only")),
                        _ => return Err(RemoteRpcError::new("invalid_params")),
                    };
                    let shown = params
                        .get("digest")
                        .and_then(Value::as_str)
                        .ok_or(RemoteRpcError::new("invalid_params"))?
                        .to_owned();
                    let now_ms = self.app.environment.now();
                    let new_turn = BotTurnId::new(self.alloc_id("turn", now_ms))
                        .map_err(|_| RemoteRpcError::new("internal_error"))?;
                    let call = BotCall::of_host(Intent::DecideCard {
                        card: card_id,
                        new: new_turn,
                        by: self.owner_id.clone(),
                        shown,
                        verdict,
                    });
                    self.turns
                        .command(&self.tenant, &self.owner_id, &call, now_ms)
                        .await
                        .map_err(|err| match err {
                            BotStoreError::NotFound => RemoteRpcError::new("not_found"),
                            BotStoreError::Refused(_) => RemoteRpcError::new("refused"),
                            _ => RemoteRpcError::new("store_unavailable"),
                        })?;

                    self.wake_tx.notify_one();
                    self.bump_and_notify();
                    Ok(Value::Null)
                }
                PhoneRemoteMethod::ThreadAct => {
                    let question_str = params
                        .get("questionId")
                        .and_then(Value::as_str)
                        .ok_or(RemoteRpcError::new("invalid_params"))?;
                    let question_id = QuestionId::new(question_str)
                        .map_err(|_| RemoteRpcError::new("invalid_params"))?;
                    let answer = params
                        .get("answer")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or(RemoteRpcError::new("invalid_params"))?
                        .to_owned();
                    let now_ms = self.app.environment.now();
                    let new_turn = BotTurnId::new(self.alloc_id("turn", now_ms))
                        .map_err(|_| RemoteRpcError::new("internal_error"))?;
                    let call = BotCall::of_host(Intent::Answer {
                        question: question_id,
                        new: new_turn,
                        by: self.owner_id.clone(),
                        answer,
                    });
                    self.turns
                        .command(&self.tenant, &self.owner_id, &call, now_ms)
                        .await
                        .map_err(|err| match err {
                            BotStoreError::NotFound => RemoteRpcError::new("not_found"),
                            BotStoreError::Refused(_) => RemoteRpcError::new("refused"),
                            _ => RemoteRpcError::new("store_unavailable"),
                        })?;

                    self.wake_tx.notify_one();
                    self.bump_and_notify();
                    Ok(Value::Null)
                }
            }
        })
    }
}

struct InFlightAccountLogin {
    generation: u64,
    code_tx: Option<oneshot::Sender<String>>,
    cancel_tx: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct ActiveAccountLoginState {
    next_generation: u64,
    snapshot: HostAccountLoginSnapshot,
    in_flight: Option<InFlightAccountLogin>,
}

struct DeviceHandles {
    toolsets: Toolsets,
    introduction: Introduction,
    transport: Arc<HttpTransport>,
    exchange: JoinHandle<byok_device::mailbox::Halt>,
    executions: Arc<Executions>,
    mailbox: SqliteMailbox,
}

struct RuntimeHandles {
    shutdown_tx: watch::Sender<bool>,
    turns_pump: JoinHandle<()>,
    store_watcher: JoinHandle<()>,
    watched_runs: Arc<Mutex<HashMap<RunId, JoinHandle<()>>>>,
    device: Option<DeviceHandles>,
}

/// Complete in-process Desktop Personal Host paired with default-off `MobileRemoteService`,
/// SQLite-backed `Turns`/`Views`, and optional embedded `byok-device` runtime.
pub struct PersonalHostBridge {
    messaging_keys: SharedSecrets,
    pub(crate) channels: Arc<byok_channels::Channels>,
    pub(crate) chats: watch::Sender<crate::messenger::States>,
    route_lock: tokio::sync::Mutex<()>,
    config: PersonalHostConfig,
    device_dir: PathBuf,
    app: App,
    store: Arc<SqliteStore>,
    /// Nobody else gets it: neither the tools and the seat of the bots nor the phones.
    tasks: TaskStore,
    #[cfg(target_os = "macos")]
    managed: Arc<crate::managed::Controller>,
    turns: Turns,
    views: Views,
    seat: Arc<BokiSeat>,
    bot_id: BotId,
    owner_id: PersonId,
    main_thread_id: ThreadId,
    client: Client,
    identity: Arc<Identity>,
    device_root: Mutex<Option<DeviceRoot>>,
    accounts: Arc<Accounts>,
    supported_account_runtimes: Vec<String>,
    account_candidates: Mutex<Vec<Candidate>>,
    account_quotas: Arc<Readings>,
    active_login: Arc<Mutex<ActiveAccountLoginState>>,
    desktop_changes_tx: watch::Sender<u64>,
    providers: Arc<Providers>,
    skills: Skills,
    pinned_skills: PinnedSkillsStore,
    remote_mcp: RemoteMcpStore,
    plugins: Plugins,
    plugin_diagnostics: Mutex<BTreeMap<String, Vec<String>>>,
    remote_handler: Arc<HostRemoteHandler>,
    remote: MobileRemoteService,
    phones: Arc<FilePhoneStore>,
    host_keys: Arc<HostKeys>,
    host_sign_key: P256PrivateKey,
    agents: Arc<LocalAgents>,
    wake_tx: Arc<Notify>,
    retry_notify: Arc<Notify>,
    needs_retry: Arc<AtomicBool>,
    bootstrap_lock: tokio::sync::Mutex<()>,
    bootstrapped: AtomicBool,
    runtime_handles: Mutex<Option<RuntimeHandles>>,
    workers: Arc<Mutex<Option<Workers>>>,
    /// The search for the agents of this computer.
    looking: Mutex<Option<Looking>>,
    relay_active: AtomicBool,
    lan_direct_active: AtomicBool,
}

impl std::fmt::Debug for PersonalHostBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersonalHostBridge")
            .field("origin", &self.client.origin())
            .field("ports", &self.listening_port_count())
            .finish_non_exhaustive()
    }
}

impl PersonalHostBridge {
    /// Opens an in-process SQLite-backed Personal Host (`0` TCP listener ports until
    /// [`Self::enable_remote`] or [`Self::enable_lan_direct`] is explicitly invoked).
    pub fn open(
        config: PersonalHostConfig,
        host_keys: Arc<HostKeys>,
        host_sign_key: P256PrivateKey,
        secrets: Box<dyn Secrets>,
    ) -> Result<Self, BridgeError> {
        let cli_root = config.storage_root.clone();
        let keys = SharedSecrets::new(Arc::from(secrets));
        Self::open_with_platform(
            config,
            host_keys,
            host_sign_key,
            Box::new(keys.clone()),
            Arc::new(board::messaging::Platforms(keys, cli_root)),
        )
    }

    /// Embedding entry point for another way to reach chat platforms.
    pub fn open_with_platform(
        config: PersonalHostConfig,
        host_keys: Arc<HostKeys>,
        host_sign_key: P256PrivateKey,
        secrets: Box<dyn Secrets>,
        platform: Arc<dyn byok_bot_collaboration::messaging::Platform>,
    ) -> Result<Self, BridgeError> {
        if host_sign_key.public_key() != *host_keys.identity().signing_key() {
            return Err(BridgeError::Remote(ListenerError::InvalidPairing(
                "host signing key does not match HostKeys identity".to_owned(),
            )));
        }
        let host_dir = config.storage_root.join("host");
        std::fs::create_dir_all(&host_dir)?;
        let device_dir = config.storage_root.join("device");
        std::fs::create_dir_all(&device_dir)?;
        let device_dir = device_dir.canonicalize()?;

        let mut address_secret = [0u8; 32];
        getrandom::fill(&mut address_secret).map_err(|e| BridgeError::Random(e.to_string()))?;

        let shared_secrets = SharedSecrets::new(Arc::from(secrets));
        let device_root = DeviceRoot::open(&device_dir)?;
        Directory::open(&device_dir)?.create_dir_all(Path::new("skills"))?;
        let effective_descriptors: Vec<Descriptor> = if !config.account_descriptors.is_empty() {
            config.account_descriptors.clone()
        } else if let RuntimeSource::Candidates(candidates) = &config.runtime_source {
            candidates
                .iter()
                .map(|c| c.brain.descriptor().clone())
                .collect()
        } else {
            Vec::new()
        };
        let mut supported_account_runtimes: Vec<String> = effective_descriptors
            .iter()
            .filter(|d| d.accounts.is_some())
            .map(|d| d.id.as_str().to_owned())
            .collect();
        supported_account_runtimes.sort();
        supported_account_runtimes.dedup();
        let accounts = Arc::new(Accounts::open(&device_root, &effective_descriptors)?);
        let providers = Arc::new(Providers::open(
            &device_root,
            Box::new(shared_secrets.clone()),
        )?);
        let pinned_skills = PinnedSkillsStore::open(&device_dir)?;
        let agents = Arc::new(LocalAgents::open(&device_dir)?);
        let skills = Skills::from_root(&device_dir.join("skills"))?;
        for (id, path) in pinned_skills.entries()? {
            let skill_id = SkillId::new(id.as_str()).map_err(|e| {
                BridgeError::InvalidInput(format!("invalid pinned skill id `{id}`: {e}"))
            })?;
            skills.pin(skill_id, &path)?;
        }
        let remote_mcp = RemoteMcpStore::open(&device_root, Box::new(shared_secrets.clone()))?;
        let plugins = Plugins::open(&device_root, skills.clone(), remote_mcp.clone())?;

        let bot_id =
            BotId::new(DEFAULT_BOT_ID).map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        let owner_id =
            PersonId::new(DEFAULT_OWNER_ID).map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        let main_thread_id = ThreadId::new(DEFAULT_MAIN_THREAD_ID)
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;

        let store = Arc::new(SqliteStore::open(&host_dir.join("byok.sqlite"))?);
        let mut board = ChannelsStore::new(store.clone(), config.tenant_id.clone());
        board.report_plugins = Some(plugins.clone());
        let chats = watch::Sender::default();
        let channels = Arc::new(byok_channels::Channels::new(Arc::new(
            crate::messenger::Words,
        )));
        let mut registry = ExtensionRegistry::default();
        registry
            .add_action(byok_bot_collaboration::messaging::send_action(
                store.clone(),
                Arc::new(crate::messenger::Router(
                    channels.clone(),
                    platform,
                    config.tenant_id.clone(),
                    chats.subscribe(),
                )),
            ))
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        registry
            .add_toolset(board::TOOLSET, None, board::tools(&board))
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        registry
            .add_toolset(
                report_tools::ID,
                None,
                vec![Box::new(report_tools::ReaderTool {
                    store: board.clone(),
                    owner: owner_id.clone(),
                })],
            )
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        for action in [report_tools::CREATE, report_tools::PATCH] {
            registry
                .add_action(Box::new(report_tools::Write {
                    store: board.clone(),
                    action,
                }))
                .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        }
        let outlook = outlook::Outlook {
            board: board.clone(),
            keys: shared_secrets.clone(),
        };
        registry
            .add_connector(outlook::ID, Arc::new(outlook.clone()))
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        registry
            .add_toolset(outlook::ID, None, vec![Box::new(outlook.clone())])
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        registry
            .add_action(Box::new(outlook))
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        let registry = Arc::new(registry);
        let seat = Arc::new(BokiSeat {
            keys: shared_secrets.clone(),
            remote_mcp: remote_mcp.clone(),
            board: board.clone(),
            installation: Mutex::new(None),
            providers: Arc::clone(&providers),
            accounts: Arc::clone(&accounts),
            skills: skills.clone(),
            default_harness_id: config.device_default_harness.clone(),
            fallback_selection: config.fallback_selection.clone(),
            agents: Arc::clone(&agents),
            prefers_local_agent: config.prefers_local_agent,
        });

        let blobs = Arc::new(FileBlobs::open(
            &host_dir.join("blobs"),
            DEFAULT_BLOB_LIMITS,
        )?);
        let turns = Turns::new(TurnParts {
            store: store.clone(),
            actions: store.clone(),
            blobs,
            registry: registry.clone(),
            environment: Arc::new(HostClock),
            product: seat.clone(),
            keep: Keep::DEFAULT,
        });
        let views = Views::new(store.clone());
        let settings = Settings {
            live_snapshot_bytes: config.live_snapshot_bytes,
            ..Settings::default()
        };
        let app = App {
            runs: turns.runs().clone(),
            #[cfg(target_os = "macos")]
            results: Arc::new(crate::managed::identity::CodeResults::new(store.clone())),
            #[cfg(not(target_os = "macos"))]
            results: Arc::new(InMemoryResults::default()),
            address_key: AddressKey::new(address_secret),
            live: Live::with_snapshot_bytes(config.live_snapshot_bytes),
            usage: Usage::default(),
            login: Arc::new(LocalDenyLogin),
            environment: Arc::new(HostClock),
            settings,
        };

        let calls = byok_host::http::ToolCalls {
            runs: turns.runs().clone(),
            registry,
            accounts: Arc::new(BoardAccounts),
            environment: Arc::new(HostClock),
            issuer: IN_PROCESS_ORIGIN.into(),
            audience: TOOL_AUDIENCE.into(),
        };
        let app_for_client = app.clone();
        let client = Client::in_process(move |req| {
            let app = app_for_client.clone();
            let calls = calls.clone();
            async move {
                match req.uri().path() {
                    "/byok/capabilities" => http::Response::new(Either::Right(Full::from(
                        r#"{"schema":"byok-capabilities-v1","capabilities":["host-mcp-task-context"]}"#,
                    ))),
                    TOOL_PATH => calls.handle(req).await.map(Either::Left),
                    _ => app.handle(req).await.map(Either::Left),
                }
            }
        });
        let identity = Arc::new(Identity::open_with_client(
            &device_root,
            config.product_id.clone(),
            client.clone(),
            Box::new(shared_secrets.clone()),
        )?);

        let revocations =
            RevocationStore::open(&config.storage_root).map_err(ListenerError::from)?;
        let phones = Arc::new(FilePhoneStore::open(&config.storage_root, &revocations)?);
        let wake_tx = Arc::new(Notify::new());
        let retry_notify = Arc::new(Notify::new());
        let needs_retry = Arc::new(AtomicBool::new(false));

        let remote_handler = Arc::new(HostRemoteHandler::new(
            app.clone(),
            turns.clone(),
            views.clone(),
            config.tenant_id.clone(),
            board,
            owner_id.clone(),
            main_thread_id.clone(),
            config.device_default_harness.clone(),
            config.host_approves,
            Arc::clone(&wake_tx),
        ));
        let listener_config = ListenerConfig::default();
        let remote = MobileRemoteService::new(
            &config.storage_root,
            Arc::clone(&host_keys),
            revocations,
            phones.clone(),
            Arc::new(boki_remote::BokiPhones(remote_handler.clone())),
            listener_config,
        );
        remote_handler.set_event_sender(remote.event_sender());

        let initial_candidates = match &config.runtime_source {
            RuntimeSource::Candidates(list) => list.clone(),
            _ => Vec::new(),
        };
        let (desktop_changes_tx, _) = watch::channel(0_u64);

        let tasks = TaskStore::new_with_socket(
            store.clone(),
            config.tenant_id.clone(),
            config.code_socket.clone(),
            config.github_cli.clone(),
        );
        #[cfg(target_os = "macos")]
        let tasks = match &config.user_environment {
            Some(environment) => tasks.with_environment(environment.clone()),
            None => tasks,
        };
        Ok(Self {
            #[cfg(target_os = "macos")]
            managed: Arc::new(crate::managed::Controller::new(
                tasks.clone(),
                views.clone(),
                owner_id.clone(),
                bot_id.to_string(),
                config.storage_root.clone(),
                config.user_environment.clone(),
            )),
            tasks,
            messaging_keys: shared_secrets,
            chats,
            channels,
            route_lock: tokio::sync::Mutex::new(()),
            config,
            device_dir,
            app,
            store,
            turns,
            views,
            seat,
            bot_id,
            owner_id,
            main_thread_id,
            client,
            identity,
            device_root: Mutex::new(Some(device_root)),
            accounts,
            supported_account_runtimes,
            account_candidates: Mutex::new(initial_candidates),
            account_quotas: Arc::default(),
            active_login: Arc::new(Mutex::new(ActiveAccountLoginState::default())),
            desktop_changes_tx,
            providers,
            skills,
            pinned_skills,
            remote_mcp,
            plugins,
            plugin_diagnostics: Mutex::new(BTreeMap::new()),
            remote_handler,
            remote,
            phones,
            host_keys,
            host_sign_key,
            agents,
            wake_tx,
            retry_notify,
            needs_retry,
            bootstrap_lock: tokio::sync::Mutex::new(()),
            bootstrapped: AtomicBool::new(false),
            runtime_handles: Mutex::new(None),
            workers: Arc::default(),
            looking: Mutex::new(None),
            relay_active: AtomicBool::new(false),
            lan_direct_active: AtomicBool::new(false),
        })
    }

    /// Only this computer's owner can grant access. Changes apply to the next turn.
    pub fn allow_agent(&self, id: &str, may: bool) -> Result<(), BridgeError> {
        if !self.agents.allow(id, may)? {
            return Err(BridgeError::InvalidInput(format!(
                "`{id}` does not need this"
            )));
        }
        self.retry_blocked();
        Ok(())
    }

    /// Until Boki quits, the agent that runs the owner's own models works without asking. The others
    /// would get more than the one tool that they asked about, see `Settings`.
    pub fn always_allow(&self) -> Result<(), BridgeError> {
        self.agents
            .until_quit(&self.config.device_default_harness)?;
        self.retry_blocked();
        Ok(())
    }

    pub(crate) fn local_brain_installers(&self) -> Option<(Workers, Vec<String>)> {
        let workers = self.workers.lock().ok()?.clone()?;
        let ids = self
            .account_candidates
            .lock()
            .ok()?
            .iter()
            .filter(|c| c.executable.is_none() && !c.brain.descriptor().provider)
            .map(|c| c.brain.descriptor().id.as_str().to_owned())
            .collect();
        Some((workers, ids))
    }

    /// Looks for the agents of this computer, beside all other work. Somebody can install one, or sign
    /// in to it, while Boki runs.
    pub fn look_for_agents(&self) -> Result<(), BridgeError> {
        let Ok(mut looking) = self.looking.lock() else {
            return Ok(());
        };
        let runs = looking.as_ref().is_some_and(Looking::runs);
        if runs || !self.config.prefers_local_agent {
            return Ok(());
        }
        // It only lists models by now, and this look does so again.
        if let Some(before) = looking.take() {
            before.task.abort();
        }
        let candidates = self.account_candidates.lock();
        let candidates = candidates.map(|c| c.clone()).unwrap_or_default();
        let scratch = create_probe_dir(&self.device_dir)?;
        let place = Place {
            home: scratch.0.clone(),
            reads: None,
            scratch: scratch.0.clone(),
            state: scratch.0.clone(),
        };
        let launch = place.launch(device_env::of_agents(std::env::vars_os()));
        let (agents, accounts) = (Arc::clone(&self.agents), Arc::clone(&self.accounts));
        let quotas = Arc::clone(&self.account_quotas);
        let workers = self.workers.lock().ok().and_then(|guard| guard.clone());
        let retry = self.blocked_turns();
        let changes = self.desktop_changes_tx.clone();
        let has_found = Arc::new(AtomicBool::new(false));
        let found = Arc::clone(&has_found);
        let task = tokio::spawn(async move {
            let _scratch = scratch;
            let detected = match workers {
                Some(workers) => match workers.detect_agents(launch.env.clone()).await {
                    Ok(detected) => detected,
                    Err(err) => {
                        log::warn!("agents: detection failed: {err}");
                        Vec::new()
                    }
                },
                None => Vec::new(),
            };
            let asked = candidates.clone();
            let said = |id: &str, status: &AccountStatus| quotas.saw(id, "default", status);
            agents
                .look(candidates, &accounts, &launch, detected, said)
                .await;
            found.store(true, Ordering::Release);
            retry();
            let changed = || Self::bump_desktop_changes(&changes);
            agents.list_models(asked, &launch, changed).await;
        });
        *looking = Some(Looking { task, has_found });
        Ok(())
    }

    /// Before a message that nothing can answer yet, as far as Boki knows.
    async fn look_when_nothing_answers(&self, thread_id: &str) -> Result<(), BridgeError> {
        let Ok(id) = ThreadId::new(thread_id) else {
            return Ok(());
        };
        let views = &self.remote_handler.views;
        let view = views
            .thread(&self.seat.board.tenant, &self.owner_id, &id)
            .await?;
        let thread = &view.thread;
        let preferred = self.seat.preferred(thread.bot()).await?;
        let wanted = thread.provider().or(preferred.as_deref());
        if self.agents.has_looked()
            && self.seat.seat(wanted)?.is_err()
            && let Err(err) = self.look_for_agents()
        {
            // The message counts more than the search.
            log::warn!("agents: {err}");
        }
        Ok(())
    }

    /// Turns that had no place may have one now.
    fn retry_blocked(&self) {
        self.blocked_turns()();
    }

    fn blocked_turns(&self) -> impl Fn() + Send + 'static {
        let (needs_retry, retry) = (self.needs_retry.clone(), self.retry_notify.clone());
        let (wake, changes) = (self.wake_tx.clone(), self.desktop_changes_tx.clone());
        move || {
            needs_retry.store(true, Ordering::Release);
            retry.notify_one();
            wake.notify_one();
            Self::bump_desktop_changes(&changes);
        }
    }

    /// Durably pairs the embedded device (idempotent across restarts), ensures the `boki` bot
    /// and main thread exist in SQLite, starts the embedded `byok-device` runtime when enabled,
    /// and spawns the `Turns::advance` pump and live progress watcher.
    pub async fn bootstrap_host(&self) -> Result<(), BridgeError> {
        let _guard = self.bootstrap_lock.lock().await;
        if self.bootstrapped.load(Ordering::Acquire) {
            return Ok(());
        }

        {
            let _route = self.route_lock.lock().await;
            if let Err(e) = self
                .seat
                .board
                .reconcile_route(&self.messaging_keys, &self.messaging())
                .await
            {
                log::warn!("Pending messaging credential cleanup: {e}");
            }
        }
        // 1. Durable in-process device enrollment (reuse stored pairing across restarts).
        let installation_id = if let Some(stored) = self.identity.pairing() {
            let _ = self.identity.resume().await;
            InstallationId::new(stored.installation.device_id.as_str())
                .map_err(|e| BridgeError::Bootstrap(e.to_string()))?
        } else {
            let issued = self
                .app
                .issue_pairing_code(Owner {
                    tenant: self.config.tenant_id.clone(),
                    product: self.config.product_id.clone(),
                })
                .await
                .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
            let paired = self.identity.pair(&issued.code).await?;
            InstallationId::new(paired.device_id.as_str())
                .map_err(|e| BridgeError::Bootstrap(e.to_string()))?
        };
        self.seat.set_installation(installation_id);

        // 2. Idempotent SQLite bot & main thread creation.
        let now_ms = self.app.environment.now();
        let profile = BotProfile {
            bot: self.bot_id.clone(),
            owner: self.owner_id.clone(),
            name: "Boki".to_owned(),
            instructions: self.config.bot_instructions.clone(),
        };
        let title = Title::new("Main").map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        if self
            .turns
            .bots()
            .bot(&self.config.tenant_id, &self.bot_id)
            .await?
            .is_none()
        {
            self.turns
                .create(
                    &self.config.tenant_id,
                    &profile,
                    self.main_thread_id.clone(),
                    title,
                    now_ms,
                )
                .await?;
        }
        self.seat
            .board
            .archive_stale(now_ms)
            .await
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        // 3. Embedded in-process `byok-device` runner unless disabled or auto-worker absent.
        let device = self.start_embedded_device().await?;
        match device {
            Some(_) => self.look_for_agents()?,
            None => self.agents.none(),
        }

        // Once nothing here can fail any more: it keeps the files of the Device open, and only the
        // shutdown ends it.
        #[cfg(target_os = "macos")]
        {
            let managed = self.managed.clone();
            let admission = self.remote_handler.admission.clone();
            let host = self.code_host();
            tokio::spawn(async move {
                if managed.recover().await.is_err() {
                    log::warn!("The work on Code tasks that broke off was not looked at");
                }
                managed.advance(host, admission).await;
            });
        }

        // 4. Spawn background `Turns::advance` pump + `store.listen_tenant` / `Live` watcher.
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let turns_pump = self.spawn_turns_pump(shutdown_rx.clone());
        let watched_runs: Arc<Mutex<HashMap<RunId, JoinHandle<()>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let store_watcher = self.spawn_store_watcher(shutdown_rx, Arc::clone(&watched_runs));

        if let Ok(mut guard) = self.runtime_handles.lock() {
            *guard = Some(RuntimeHandles {
                shutdown_tx,
                turns_pump,
                store_watcher,
                watched_runs,
                device,
            });
        }
        self.bootstrapped.store(true, Ordering::Release);
        self.wake_tx.notify_one();
        self.remote_handler.bump_and_notify();
        Ok(())
    }

    async fn start_embedded_device(&self) -> Result<Option<DeviceHandles>, BridgeError> {
        let candidates_or_worker = match &self.config.runtime_source {
            RuntimeSource::Disabled => return Ok(None),
            RuntimeSource::AutoWorker => match resolve_auto_worker_bin() {
                Some(path) => ResolvedRuntime::Worker(path),
                None => {
                    log::debug!(
                        "No boki-worker binary found (checked {WORKER_BIN_ENV}, sibling, parent); skipping embedded device loop."
                    );
                    return Ok(None);
                }
            },
            RuntimeSource::WorkerBinary(path) => {
                if !path.is_file() {
                    return Err(BridgeError::Bootstrap(format!(
                        "worker binary does not exist: {}",
                        path.display()
                    )));
                }
                let canonical = path.canonicalize().map_err(|e| {
                    BridgeError::Bootstrap(format!(
                        "failed to canonicalize worker binary {}: {e}",
                        path.display()
                    ))
                })?;
                ResolvedRuntime::Worker(canonical)
            }
            RuntimeSource::Candidates(candidates) => {
                ResolvedRuntime::Candidates(candidates.clone())
            }
        };

        let device_root = self
            .device_root
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .ok_or_else(|| BridgeError::Bootstrap("device root already consumed".to_owned()))?;
        let homes = device_root.recover().await;
        let env = device_env::of_agents(std::env::vars_os());
        let mut active_workers = None;
        #[cfg(target_os = "macos")]
        let code_worker = match &candidates_or_worker {
            ResolvedRuntime::Worker(path) => path.canonicalize().ok(),
            _ => None,
        };
        let candidates = match candidates_or_worker {
            ResolvedRuntime::Candidates(list) => list,
            ResolvedRuntime::Worker(worker_bin) => {
                let workers = homes.workers(worker_bin.clone());
                active_workers = Some(workers.clone());
                let known = workers
                    .brains(env.clone())
                    .await
                    .map_err(|e| BridgeError::Bootstrap(format!("worker probe failed: {e}")))?;
                known
                    .into_iter()
                    .map(|rt| {
                        let executable = resolve_runtime_bin(
                            rt.descriptor().id.as_str(),
                            &self.config.runtime_executables,
                            &worker_bin,
                        );
                        Candidate {
                            brain: Arc::new(rt),
                            executable,
                        }
                    })
                    .collect()
            }
        };
        if let Ok(mut guard) = self.workers.lock() {
            *guard = active_workers;
        }

        if let Ok(mut guard) = self.account_candidates.lock() {
            *guard = candidates.clone();
        }
        // They cannot ask the Host about their own tools. They follow the rules of their user, and the
        // Host still approves the tools that Boki gives them.
        let own_rules = candidates
            .iter()
            .map(|candidate| candidate.brain.descriptor())
            .filter(|can| !can.tool_gate)
            .map(|can| can.id.clone())
            .collect();
        let candidates = candidates
            .into_iter()
            .map(crate::agents::for_execution)
            .collect();
        let runtimes = Brains::new(candidates, Arc::clone(&self.providers))
            .with_consent(self.agents.consent())
            .with_own_rules(own_rules)
            .with_accounts(Arc::clone(&self.accounts));
        let scan = runtimes
            .scan(&homes, env.clone(), self.config.host_approves)
            .await
            .map_err(|e| BridgeError::Bootstrap(format!("runtime scan failed: {e}")))?;
        let assertions = Assertions::new(self.identity.clone(), [TOOL_AUDIENCE.into()])
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        let definitions = board::definitions()
            .into_iter()
            .map(|(d, reads)| gateway::Definition {
                name: d.name,
                description: d.description,
                input_schema: serde_json::value::RawValue::from_string(d.input_schema)
                    .expect("board schema"),
                only_reads: reads,
                is_harmless: true,
            })
            .collect();
        let calendar = outlook::definition();
        let read = report_tools::read_definition();
        let toolsets = Toolsets::new(
            assertions,
            vec![
                Toolset {
                    id: ToolsetId::new(report_tools::ID).expect("report toolset id"),
                    listed: gateway::Listed::new(
                        report_tools::ID,
                        vec![gateway::Definition {
                            name: read.name,
                            description: read.description,
                            input_schema: serde_json::value::RawValue::from_string(
                                read.input_schema,
                            )
                            .expect("report schema"),
                            only_reads: true,
                            is_harmless: true,
                        }],
                    ),
                    audience: TOOL_AUDIENCE.into(),
                    path: TOOL_PATH.into(),
                },
                Toolset {
                    id: toolset_id(),
                    listed: gateway::Listed::new(board::TOOLSET, definitions),
                    audience: TOOL_AUDIENCE.into(),
                    path: TOOL_PATH.into(),
                },
                Toolset {
                    id: ToolsetId::new(outlook::ID).expect("reserved Outlook id"),
                    listed: gateway::Listed::new(
                        outlook::ID,
                        vec![gateway::Definition {
                            name: calendar.name,
                            description: calendar.description,
                            input_schema: serde_json::value::RawValue::from_string(
                                calendar.input_schema,
                            )
                            .expect("calendar schema"),
                            only_reads: true,
                            is_harmless: false,
                        }],
                    ),
                    audience: TOOL_AUDIENCE.into(),
                    path: TOOL_PATH.into(),
                },
            ],
        )
        .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        let plugin_ids = self
            .plugins
            .list()
            .into_iter()
            .flat_map(|p| p.mcp_servers)
            .map(|s| s.id.as_str().to_owned())
            .collect::<BTreeSet<_>>();
        let remotes = self
            .remote_mcp
            .list_servers()?
            .into_iter()
            .filter(|s| !plugin_ids.contains(&s.id))
            .map(|s| remote_tool(&s.id))
            .collect::<Result<Vec<_>, _>>()?;
        let toolsets = toolsets
            .with_remote(self.remote_mcp.clone(), remotes)
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?
            .with_plugins(self.plugins.clone(), None, None);
        let introduction = Introduction::of_tasks(env!("CARGO_PKG_VERSION"), scan)
            .map_err(|e| BridgeError::Bootstrap(format!("device introduction failed: {e}")))?
            .with_toolsets(&toolsets)
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?
            .with_skills()
            .map_err(|e| BridgeError::Bootstrap(format!("skill capability failed: {e}")))?;
        let transport = Arc::new(HttpTransport::new(
            Arc::clone(&self.identity),
            introduction.clone(),
        )?);
        let mailbox = SqliteMailbox::open(&self.device_dir.join(transport.mailbox_file()))?;
        let journal = SqliteJournal::open(&self.device_dir.join(transport.journal_file()))?;
        let (post, connection) = Connection::open(Arc::new(mailbox.clone())).await?;
        let profile_store =
            SqliteProfileStore::open(&self.device_dir.join(transport.profiles_file()))?;
        let profiles = Arc::new(transport.profiles(Arc::new(profile_store)));
        let blobs = Arc::new(transport.blobs());
        let outbox = Arc::new(TaskOutbox::new(
            post,
            transport.speaker(),
            Some(blobs.clone()),
            profiles,
        ));
        let admission = TaskAdmission::new(
            runtimes,
            env,
            self.config.host_approves,
            blobs,
            outbox.clone(),
        )
        .with_toolsets(toolsets.clone())
        .with_skills(self.skills.clone());
        #[cfg(target_os = "macos")]
        let admission = crate::managed::device::ProjectAdmission {
            inner: admission,
            controller: self.managed.clone(),
            worker: code_worker,
            outbox: outbox.clone(),
        };
        let workspaces = Arc::new(AgentWorkspaces::new(&homes, Arc::new(admission)));
        let executions =
            Executions::open(homes, Arc::new(journal), workspaces, outbox.clone()).await?;
        let executions = Arc::new(executions);
        self.seat.board.captures.attach(&executions);
        let tasks = Arc::new(Tasks::new((*executions).clone(), outbox));
        let channel = transport.clone();
        let exchange = tokio::spawn(async move {
            let halt = connection.run(&*channel, tasks).await;
            log::warn!("embedded device connection halted: {halt:?}");
            halt
        });
        Ok(Some(DeviceHandles {
            introduction,
            transport,
            toolsets,
            exchange,
            executions,
            mailbox,
        }))
    }

    fn spawn_turns_pump(&self, mut shutdown_rx: watch::Receiver<bool>) -> JoinHandle<()> {
        let turns = self.turns.clone();
        let tenant = self.config.tenant_id.clone();
        let handler = self.remote_handler.clone();
        let wake_tx = Arc::clone(&self.wake_tx);
        let retry_notify = Arc::clone(&self.retry_notify);
        let needs_retry = Arc::clone(&self.needs_retry);
        let env = self.app.environment.clone();
        let timers = board::Timers::new(&turns, &handler.board);
        tokio::spawn(async move {
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }
                let now_ms = env.now();
                let admission = Arc::new(handler.admission.clone().read_owned().await);
                if needs_retry.swap(false, Ordering::AcqRel)
                    && let Ok((agents, _)) = handler.load_bot_and_threads(now_ms).await
                {
                    for a in agents {
                        if a.standing == Standing::Active
                            && let Ok(id) = BotId::new(a.id)
                            && let Err(err) = turns.retry(&tenant, &id, now_ms).await
                        {
                            log::warn!("retry {id}: {err}")
                        }
                    }
                }
                let coordinator = Coordinator {
                    board: &handler.board,
                    turns: &turns,
                    owner: &handler.owner_id,
                    now: now_ms,
                };
                timers.advance(now_ms).await;
                match coordinator.advance().await {
                    Ok(true) => wake_tx.notify_one(),
                    Ok(false) => {}
                    Err(err) => log::warn!("board: {err}"),
                }
                if let Err(e) = coordinator.install_limits().await {
                    log::warn!("pending topic budget: {e}");
                    sleep(PUMP_MAX_WAIT).await;
                    continue;
                }
                if let Err(e) = turns.actions().advance().await {
                    log::warn!("action recovery: {e}")
                }
                match timers.messaging.advance().await {
                    Ok(errors) => {
                        for (_, err) in errors {
                            log::warn!("Platform recovery: {err}")
                        }
                    }
                    Err(err) => log::warn!("Platform recovery: {err}"),
                }
                match timers.messaging.due().await {
                    Ok(due) => {
                        for row in due {
                            let messaging = timers.messaging.clone();
                            let wake = wake_tx.clone();
                            let acting = admission.clone();
                            tokio::spawn(async move {
                                let _permit = acting;
                                if let Err(err) = messaging.send(&row).await {
                                    log::warn!("Platform delivery: {err}")
                                }
                                wake.notify_one();
                            });
                        }
                    }
                    Err(err) => log::warn!("Platform queue: {err}"),
                }
                match turns.advance(now_ms).await {
                    Ok(round) => {
                        for approved in round.approved {
                            let turns = turns.clone();
                            let wake = wake_tx.clone();
                            let acting = admission.clone();
                            tokio::spawn(async move {
                                let _permit = acting;
                                if let Err(err) = report_tools::act(&turns, &approved).await {
                                    log::warn!("action: {err}")
                                }
                                wake.notify_one();
                            });
                        }
                        for trouble in round.failed {
                            log::warn!("Turns::advance trouble: {trouble}");
                        }
                    }
                    Err(err) => {
                        log::warn!("Turns::advance failed: {err}");
                    }
                }
                drop(admission);
                let sleep_for = match timers.next(&turns).await {
                    Some(wake_at) => {
                        let now_after = env.now();
                        let delta_ms = wake_at.saturating_sub(now_after);
                        Duration::from_millis(delta_ms).clamp(PUMP_MIN_WAIT, PUMP_MAX_WAIT)
                    }
                    None => PUMP_MAX_WAIT,
                };
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    () = wake_tx.notified() => {}
                    () = retry_notify.notified() => {}
                    () = sleep(sleep_for) => {}
                }
            }
        })
    }

    fn spawn_store_watcher(
        &self,
        mut shutdown_rx: watch::Receiver<bool>,
        watched_runs: Arc<Mutex<HashMap<RunId, JoinHandle<()>>>>,
    ) -> JoinHandle<()> {
        let handler = Arc::clone(&self.remote_handler);
        let store = Arc::clone(&self.store);
        let tenant = self.config.tenant_id.clone();

        tokio::spawn(async move {
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }
                // Subscribe before reading so no concurrent SQLite commit is missed.
                let news = match store.listen_tenant(&tenant).await {
                    Ok(news) => Some(news),
                    Err(err) => {
                        log::warn!("listen_tenant failed: {err}");
                        None
                    }
                };
                handler.wake_tx.notify_one();
                let now_ms = handler.app.environment.now();
                if let Ok((_, threads)) = handler.load_bot_and_threads(now_ms).await {
                    let active: Vec<_> = threads
                        .iter()
                        .filter_map(|tv| {
                            tv.thread.running().map(|r| {
                                (
                                    r.run.clone(),
                                    r.turn.as_str().to_owned(),
                                    tv.thread.bot().clone(),
                                )
                            })
                        })
                        .collect();
                    // Reap completed watchers before spawning new ones.
                    if let Ok(mut map) = watched_runs.lock() {
                        map.retain(|_, handle| !handle.is_finished());
                    }
                    for (run_id, turn_id, bot) in active {
                        let already = watched_runs
                            .lock()
                            .ok()
                            .is_some_and(|map| map.contains_key(&run_id));
                        if already {
                            continue;
                        }
                        if let Ok(Some(watch)) = handler.app.watch(&tenant, &run_id).await {
                            let h = Arc::clone(&handler);
                            let run = run_id.as_str().to_owned();
                            let task = tokio::spawn(async move {
                                let _scope = h.board.observe_tables(run, &bot).await;
                                run_live_watch(h, watch, turn_id).await;
                            });
                            if let Ok(mut map) = watched_runs.lock() {
                                map.insert(run_id, task);
                            } else {
                                task.abort();
                            }
                        }
                    }
                }
                handler.bump_and_notify();
                if let Some(news) = news {
                    tokio::select! {
                        _=shutdown_rx.changed()=>break,
                        ()=news=>{}
                    }
                    continue;
                }
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    () = sleep(PUMP_MAX_WAIT) => {}
                }
            }
        })
    }

    fn trigger_retry(&self) {
        self.needs_retry.store(true, Ordering::Release);
        self.retry_notify.notify_one();
    }

    /// Cleanly stops background `Turns` and `Live` tasks, disables remote listeners, halts the
    /// embedded `byok-device` runner, stops active executions (bounded to 10s), and briefly
    /// flushes the device mailbox (bounded to 1s).
    pub async fn shutdown(&self) {
        #[cfg(target_os = "macos")]
        tokio::join!(self.managed.close(), self.managed.close_deliveries());
        let in_flight_login = self
            .active_login
            .lock()
            .ok()
            .and_then(|mut guard| guard.in_flight.take());
        if let Some(mut login) = in_flight_login {
            if let Some(cancel_tx) = login.cancel_tx.take() {
                let _ = cancel_tx.send(());
            }
            if timeout(STOP_TIMEOUT, &mut login.task).await.is_err() {
                login.task.abort();
                let _ = login.task.await;
            }
        }
        let looking = self.looking.lock().ok().and_then(|mut look| look.take());
        if let Some(looking) = looking {
            looking.task.abort();
            let _ = looking.task.await;
        }
        if let Ok(mut guard) = self.workers.lock() {
            guard.take();
        }
        let handles = self.runtime_handles.lock().ok().and_then(|mut g| g.take());
        self.disable_remote().await;
        if let Some(handles) = handles {
            let _ = handles.shutdown_tx.send(true);
            handles.turns_pump.abort();
            let _ = handles.turns_pump.await;
            handles.store_watcher.abort();
            let _ = handles.store_watcher.await;
            let live_handles: Vec<JoinHandle<()>> = handles
                .watched_runs
                .lock()
                .ok()
                .map(|mut map| map.drain().map(|(_, h)| h).collect())
                .unwrap_or_default();
            for handle in live_handles {
                handle.abort();
                let _ = handle.await;
            }
            if let Some(device) = handles.device {
                device.exchange.abort();
                let _ = device.exchange.await;
                if timeout(STOP_TIMEOUT, device.executions.stop())
                    .await
                    .is_err()
                {
                    log::warn!("embedded executions did not stop within {STOP_TIMEOUT:?}");
                }
                let mailbox = device.mailbox;
                let flush = async move {
                    let empty = BTreeSet::new();
                    loop {
                        match mailbox.waiting(&empty, 1, 1).await {
                            Ok(waiting) if waiting.is_empty() => return,
                            Ok(_) => sleep(Duration::from_millis(50)).await,
                            Err(_) => return,
                        }
                    }
                };
                let _ = timeout(MAILBOX_FLUSH_TIMEOUT, flush).await;
            }
        }
    }

    /// Fixed virtual origin used by the in-process transport (`https://byok.internal`).
    pub fn identity_origin(&self) -> &str {
        IN_PROCESS_ORIGIN
    }

    pub fn app(&self) -> &App {
        &self.app
    }

    pub fn turns(&self) -> &Turns {
        &self.turns
    }

    pub(crate) async fn messenger_bots(
        &self,
    ) -> Result<Vec<(String, String)>, board::ChannelError> {
        let agents = Coordinator {
            board: &self.seat.board,
            turns: &self.turns,
            owner: &self.owner_id,
            now: self.app.environment.now(),
        }
        .roster()
        .await?;
        Ok(crate::messenger::roster(&agents))
    }

    pub(crate) async fn messenger_seat(
        &self,
        bot: &str,
    ) -> Result<byok_channels::Seat, board::ChannelError> {
        let bot = BotId::new(bot).map_err(|_| board::ChannelError::NotFound)?;
        let thread = Coordinator {
            board: &self.seat.board,
            turns: &self.turns,
            owner: &self.owner_id,
            now: self.app.environment.now(),
        }
        .active(&bot)
        .await?;
        Ok(byok_channels::Seat {
            person: self.owner_id.clone(),
            thread,
        })
    }

    pub(crate) fn messenger_heard(&self) {
        self.wake_tx.notify_one();
        self.remote_handler.bump_and_notify();
    }

    pub fn messaging(&self) -> byok_bot_collaboration::messaging::Messaging {
        byok_bot_collaboration::messaging::Messaging::new(
            self.store.clone(),
            self.turns.actions().clone(),
        )
    }

    pub fn views(&self) -> &Views {
        &self.views
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn identity(&self) -> &Arc<Identity> {
        &self.identity
    }

    pub fn accounts(&self) -> &Accounts {
        &self.accounts
    }

    pub fn providers(&self) -> &Providers {
        &self.providers
    }

    pub fn skills(&self) -> &Skills {
        &self.skills
    }

    pub fn remote_mcp(&self) -> &RemoteMcpStore {
        &self.remote_mcp
    }

    pub fn plugins(&self) -> &Plugins {
        &self.plugins
    }

    /// Pauses or resumes a device-managed account (system default account is immutable).
    pub fn set_account_paused(
        &self,
        runtime: &str,
        id: &str,
        paused: bool,
    ) -> Result<(), BridgeError> {
        self.accounts.set_paused(runtime, id, paused)?;
        Ok(())
    }

    /// Renames a device-managed account label (system default account is immutable).
    pub fn rename_account(&self, runtime: &str, id: &str, label: &str) -> Result<(), BridgeError> {
        self.accounts.rename(runtime, id, label)?;
        Ok(())
    }

    /// Deletes a device-managed account and its isolated directory.
    pub fn delete_account(&self, runtime: &str, id: &str) -> Result<(), BridgeError> {
        self.accounts.delete(runtime, id)?;
        self.account_quotas.forget(runtime, id);
        Self::bump_desktop_changes(&self.desktop_changes_tx);
        Ok(())
    }

    /// Subscribes to desktop-only bridge state changes (interactive login and quota probes).
    pub fn subscribe_desktop_changes(&self) -> watch::Receiver<u64> {
        self.desktop_changes_tx.subscribe()
    }

    fn bump_desktop_changes(tx: &watch::Sender<u64>) {
        tx.send_modify(|v| *v = v.saturating_add(1));
    }

    async fn resolve_account_runtime(
        &self,
        runtime_id: &str,
    ) -> Result<(Candidate, Launch, Vec<ProbeDirGuard>), BridgeError> {
        let runtime_id = runtime_id.trim();
        if !self.accounts.supports(runtime_id) {
            return Err(BridgeError::Account(AccountError::Unsupported(
                runtime_id.to_owned(),
            )));
        }
        let mut guards = Vec::new();
        let cached = self.account_candidates.lock().ok().and_then(|list| {
            list.iter()
                .find(|c| c.brain.descriptor().id.as_str() == runtime_id)
                .cloned()
        });
        let candidate = if let Some(found) = cached {
            found
        } else {
            match &self.config.runtime_source {
                RuntimeSource::Candidates(list) => list
                    .iter()
                    .find(|c| c.brain.descriptor().id.as_str() == runtime_id)
                    .cloned()
                    .ok_or_else(|| {
                        BridgeError::Bootstrap(format!(
                            "runtime `{runtime_id}` is not available on this device"
                        ))
                    })?,
                RuntimeSource::AutoWorker | RuntimeSource::WorkerBinary(_) => {
                    let worker_bin = match &self.config.runtime_source {
                        RuntimeSource::AutoWorker => {
                            resolve_auto_worker_bin().ok_or_else(|| {
                                BridgeError::Bootstrap(
                                    "no boki-worker binary found for account operations".to_owned(),
                                )
                            })?
                        }
                        RuntimeSource::WorkerBinary(path) => {
                            if !path.is_file() {
                                return Err(BridgeError::Bootstrap(format!(
                                    "worker binary does not exist: {}",
                                    path.display()
                                )));
                            }
                            path.canonicalize().map_err(|e| {
                                BridgeError::Bootstrap(format!(
                                    "failed to canonicalize worker binary {}: {e}",
                                    path.display()
                                ))
                            })?
                        }
                        _ => unreachable!("matched worker runtime sources"),
                    };
                    let records_guard = create_probe_dir(&self.device_dir)?;
                    let workers =
                        Workers::open(worker_bin.clone(), &records_guard.0).map_err(|e| {
                            BridgeError::Bootstrap(format!("worker probe setup failed: {e}"))
                        })?;
                    let env = device_env::of_agents(std::env::vars_os());
                    let runtimes = workers
                        .brains(env)
                        .await
                        .map_err(|e| BridgeError::Bootstrap(format!("worker probe failed: {e}")))?;
                    let rt = runtimes
                        .into_iter()
                        .find(|r| r.descriptor().id.as_str() == runtime_id)
                        .ok_or_else(|| {
                            BridgeError::Bootstrap(format!(
                                "runtime `{runtime_id}` is not available on this device"
                            ))
                        })?;
                    let executable = resolve_runtime_bin(
                        runtime_id,
                        &self.config.runtime_executables,
                        &worker_bin,
                    );
                    guards.push(records_guard);
                    Candidate {
                        brain: Arc::new(rt),
                        executable,
                    }
                }
                RuntimeSource::Disabled => {
                    return Err(BridgeError::Bootstrap(format!(
                        "runtime `{runtime_id}` is not available on this device"
                    )));
                }
            }
        };
        let scratch_guard = create_probe_dir(&self.device_dir)?;
        let place = Place {
            home: scratch_guard.0.clone(),
            reads: None,
            scratch: scratch_guard.0.clone(),
            state: scratch_guard.0.clone(),
        };
        let mut launch = place.launch(device_env::of_agents(std::env::vars_os()));
        launch.executable.clone_from(&candidate.executable);
        guards.push(scratch_guard);
        Ok((candidate, launch, guards))
    }

    /// Starts an interactive account sign-in using the default deadline via
    /// `byok_device::accounts::Accounts::run_login_interactive`.
    pub async fn start_account_login(
        &self,
        runtime: &str,
        account_id: Option<&str>,
        label: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.start_account_login_with_deadline(runtime, account_id, label, ACCOUNT_LOGIN_DEADLINE)
            .await
    }

    /// Starts an interactive account sign-in bounded by `deadline`.
    pub async fn start_account_login_with_deadline(
        &self,
        runtime: &str,
        account_id: Option<&str>,
        label: Option<&str>,
        deadline: Duration,
    ) -> Result<(), BridgeError> {
        let runtime = runtime.trim();
        let (target, target_account_id) = match account_id.map(str::trim).filter(|s| !s.is_empty())
        {
            None => (LoginTarget::New, None),
            Some("default") => (LoginTarget::Default, Some("default".to_owned())),
            Some(id) => {
                let exists = self
                    .accounts
                    .list_managed(Some(runtime))
                    .into_iter()
                    .any(|a| a.id == id);
                if !exists {
                    return Err(BridgeError::Account(AccountError::NotFound(
                        runtime.to_owned(),
                        id.to_owned(),
                    )));
                }
                (LoginTarget::Account(id.to_owned()), Some(id.to_owned()))
            }
        };
        let desired_label = label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        {
            let guard = self
                .active_login
                .lock()
                .map_err(|_| BridgeError::Bootstrap("account login lock poisoned".to_owned()))?;
            if guard.in_flight.is_some() {
                return Err(BridgeError::Account(AccountError::LoginBusy));
            }
        }

        let (candidate, mut base_launch, guards) = self.resolve_account_runtime(runtime).await?;
        let executable = if let Some(exe) = candidate.executable.clone() {
            exe
        } else {
            probe_runtime(&*candidate.brain, base_launch.clone())
                .await
                .map_err(|e| {
                    BridgeError::Bootstrap(format!(
                        "runtime `{runtime}` executable probe failed: {e}"
                    ))
                })?
                .executable
        };
        base_launch.executable = Some(executable.clone());

        let mut guard = self
            .active_login
            .lock()
            .map_err(|_| BridgeError::Bootstrap("account login lock poisoned".to_owned()))?;
        if guard.in_flight.is_some() {
            return Err(BridgeError::Account(AccountError::LoginBusy));
        }

        guard.next_generation = guard.next_generation.saturating_add(1);
        let generation = guard.next_generation;
        let runtime_owned = runtime.to_owned();
        let (challenge_tx, mut challenge_rx) = watch::channel(SignInChallenge::default());
        let (code_tx, code_rx) = oneshot::channel();
        let (cancel_tx, cancel_rx) = oneshot::channel();

        // From here on the CLI can replace the sign-in, also when this one fails later.
        if let Some(id) = &target_account_id {
            self.account_quotas.forget(runtime, id);
        }
        guard.snapshot = HostAccountLoginSnapshot::Running {
            runtime: runtime_owned.clone(),
            account_id: target_account_id.clone(),
            url: None,
            user_code: None,
            needs_code: false,
            code_submitted: false,
        };

        let accounts = Arc::clone(&self.accounts);
        let agents = Arc::clone(&self.agents);
        let account_quotas = Arc::clone(&self.account_quotas);
        let active_login = Arc::clone(&self.active_login);
        let desktop_changes_tx = self.desktop_changes_tx.clone();
        let wake_tx = Arc::clone(&self.wake_tx);
        let retry_notify = Arc::clone(&self.retry_notify);
        let needs_retry = Arc::clone(&self.needs_retry);

        let task = tokio::spawn(async move {
            let _guards = guards;
            let login_fut = accounts.run_login_interactive(
                &*candidate.brain,
                &executable,
                target,
                base_launch,
                deadline,
                LoginInteraction {
                    challenge: challenge_tx,
                    code: code_rx,
                    cancel: cancel_rx,
                },
            );
            tokio::pin!(login_fut);
            let mut challenge_open = true;
            let outcome = loop {
                tokio::select! {
                    res = &mut login_fut => break res,
                    changed = challenge_rx.changed(), if challenge_open => {
                        match changed {
                            Ok(()) => {
                                let ch = challenge_rx.borrow().clone();
                                if let Ok(mut state) = active_login.lock()
                                    && state
                                        .in_flight
                                        .as_ref()
                                        .is_some_and(|s| s.generation == generation)
                                    && let HostAccountLoginSnapshot::Running {
                                        url,
                                        user_code,
                                        needs_code,
                                        ..
                                    } = &mut state.snapshot
                                {
                                    *url = ch.url;
                                    *user_code = ch.user_code;
                                    *needs_code = ch.needs_code;
                                    Self::bump_desktop_changes(&desktop_changes_tx);
                                }
                            }
                            Err(_) => {
                                challenge_open = false;
                            }
                        }
                    }
                }
            };

            if let Some(id) = &target_account_id {
                account_quotas.forget(&runtime_owned, id);
            }
            let next_snapshot = match outcome {
                Ok(LoginOutcome::Registered(mut acct)) => {
                    if let Some(lbl) = desired_label.as_deref()
                        && let Ok(renamed) = accounts.rename(&runtime_owned, &acct.id, lbl)
                    {
                        acct = renamed;
                    }
                    needs_retry.store(true, Ordering::Release);
                    retry_notify.notify_one();
                    wake_tx.notify_one();
                    let who = acct.identity.email.as_deref().unwrap_or(&acct.label);
                    HostAccountLoginSnapshot::Completed {
                        runtime: runtime_owned,
                        account_id: acct.id.clone(),
                        summary: format!("Signed in {who}"),
                    }
                }
                Ok(LoginOutcome::Updated(acct)) => {
                    needs_retry.store(true, Ordering::Release);
                    retry_notify.notify_one();
                    wake_tx.notify_one();
                    let who = acct.identity.email.as_deref().unwrap_or(&acct.label);
                    HostAccountLoginSnapshot::Completed {
                        runtime: runtime_owned,
                        account_id: acct.id.clone(),
                        summary: format!("Signed in {who}"),
                    }
                }
                Ok(LoginOutcome::DefaultSignedIn(status)) => {
                    agents.says(&runtime_owned, &status);
                    needs_retry.store(true, Ordering::Release);
                    retry_notify.notify_one();
                    wake_tx.notify_one();
                    HostAccountLoginSnapshot::Completed {
                        runtime: runtime_owned,
                        account_id: "default".to_owned(),
                        summary: format_account_status_summary(&status),
                    }
                }
                Ok(LoginOutcome::Cancelled { .. }) => HostAccountLoginSnapshot::Idle,
                Ok(LoginOutcome::TimedOut { .. }) => HostAccountLoginSnapshot::Failed {
                    runtime: runtime_owned,
                    message: "Sign-in took too long.".to_owned(),
                },
                Ok(LoginOutcome::Failed { reason, .. }) => {
                    let message = match reason {
                        "no_link" => {
                            "Sign-in exited before emitting a verified HTTPS sign-in link."
                                .to_owned()
                        }
                        "duplicate" => {
                            "That account is already registered for this runtime.".to_owned()
                        }
                        "no_identity" => {
                            "The runtime did not report a signed-in account email after sign-in."
                                .to_owned()
                        }
                        "exited" => "The sign-in command exited before completing authentication."
                            .to_owned(),
                        other => format!("Sign-in failed ({other})."),
                    };
                    HostAccountLoginSnapshot::Failed {
                        runtime: runtime_owned,
                        message,
                    }
                }
                Err(err) => HostAccountLoginSnapshot::Failed {
                    runtime: runtime_owned,
                    message: err.to_string(),
                },
            };

            if let Ok(mut state) = active_login.lock()
                && state
                    .in_flight
                    .as_ref()
                    .is_some_and(|s| s.generation == generation)
            {
                state.in_flight = None;
                state.snapshot = next_snapshot;
                Self::bump_desktop_changes(&desktop_changes_tx);
            }
        });

        guard.in_flight = Some(InFlightAccountLogin {
            generation,
            code_tx: Some(code_tx),
            cancel_tx: Some(cancel_tx),
            task,
        });
        Self::bump_desktop_changes(&self.desktop_changes_tx);
        Ok(())
    }

    /// Submits a one-time pasted authorization code to the active interactive login (never logged).
    pub fn submit_account_login_code(&self, code: &str) -> Result<(), BridgeError> {
        let mut code_buf = Zeroizing::new(code.trim().to_owned());
        if code_buf.is_empty() {
            return Err(BridgeError::InvalidInput(
                "authorization code is required".to_owned(),
            ));
        }
        let code_tx = {
            let mut guard = self
                .active_login
                .lock()
                .map_err(|_| BridgeError::Bootstrap("account login lock poisoned".to_owned()))?;
            let Some(login) = guard.in_flight.as_mut() else {
                return Err(BridgeError::InvalidInput(
                    "no active sign-in is waiting for an authorization code".to_owned(),
                ));
            };
            let Some(tx) = login.code_tx.take() else {
                return Err(BridgeError::InvalidInput(
                    "no active sign-in is waiting for an authorization code".to_owned(),
                ));
            };
            if let HostAccountLoginSnapshot::Running { code_submitted, .. } = &mut guard.snapshot {
                *code_submitted = true;
            }
            tx
        };
        let payload = std::mem::take(&mut *code_buf);
        if code_tx.send(payload).is_err() {
            return Err(BridgeError::InvalidInput(
                "sign-in process is no longer accepting an authorization code".to_owned(),
            ));
        }
        Self::bump_desktop_changes(&self.desktop_changes_tx);
        Ok(())
    }

    /// Cancels an active interactive login, or clears a completed/failed banner.
    pub fn cancel_account_login(&self) -> bool {
        let Ok(mut guard) = self.active_login.lock() else {
            return false;
        };
        if let Some(login) = guard.in_flight.as_mut() {
            if let Some(cancel_tx) = login.cancel_tx.take() {
                let _ = cancel_tx.send(());
                return true;
            }
            return false;
        }
        if !matches!(guard.snapshot, HostAccountLoginSnapshot::Idle) {
            guard.snapshot = HostAccountLoginSnapshot::Idle;
            Self::bump_desktop_changes(&self.desktop_changes_tx);
            return true;
        }
        false
    }

    /// Asks for the usage of one account, and shows it. Waiting turns stay as they are, whatever the
    /// answer: [`Self::look_for_agents`] and a sign-in try them again.
    pub async fn probe_account_quota(
        &self,
        runtime: &str,
        account_id: Option<&str>,
    ) -> Result<HostAccountQuotaSnapshot, BridgeError> {
        self.probe_account_quota_within(runtime, account_id, QUOTA_WITHIN)
            .await
    }

    /// [`Self::probe_account_quota`] with a time limit for all of its questions together.
    pub async fn probe_account_quota_within(
        &self,
        runtime: &str,
        account_id: Option<&str>,
        within: Duration,
    ) -> Result<HostAccountQuotaSnapshot, BridgeError> {
        let runtime = runtime.trim();
        let account = account_id
            .map(str::trim)
            .filter(|id| !id.is_empty() && *id != "default");
        if !self.accounts.supports(runtime) {
            return Err(AccountError::Unsupported(runtime.to_owned()).into());
        }
        let owner = match account {
            None => None,
            Some(id) => {
                let known = self.accounts.get(runtime, id);
                let not_found = || AccountError::NotFound(runtime.to_owned(), id.to_owned());
                Some(known.ok_or_else(not_found)?.identity)
            }
        };
        let ask = async {
            let mut status = None;
            let asked = async {
                let (candidate, launch, _guards) = self.resolve_account_runtime(runtime).await?;
                let runtime = &*candidate.brain;
                let said = self.accounts.probe_status(runtime, account, launch.clone());
                status = Some(said.await?);
                Ok::<_, BridgeError>(self.accounts.probe_usage(runtime, account, launch).await?)
            };
            let usage = match timeout(within, asked).await {
                Ok(Ok(usage)) => Ok(usage),
                Ok(Err(_)) => Err(CheckFailure::NoAnswer),
                Err(_) => Err(CheckFailure::TimedOut),
            };
            if let Err(why) = usage {
                log::warn!("usage of {runtime}: {why:?}");
            }
            Heard { status, usage }
        };
        let account_id = account.unwrap_or("default");
        let quota = self
            .account_quotas
            .check(
                runtime,
                account_id,
                owner.as_ref(),
                ask,
                || self.app.environment.now(),
                || Self::bump_desktop_changes(&self.desktop_changes_tx),
            )
            .await
            .ok_or(BridgeError::SignInChanged)?;
        Ok(HostAccountQuotaSnapshot {
            runtime: runtime.to_owned(),
            account_id: account_id.to_owned(),
            verification_required: quota.needs_sign_in(),
            quota,
        })
    }

    /// [`Self::save_provider_draft`] for a service that is not in the catalog.
    pub fn save_provider(
        &self,
        name: &str,
        protocol: &str,
        base_url: &str,
        model: &str,
        api_key: &str,
    ) -> Result<(), BridgeError> {
        let draft = ProviderDraft {
            name: name.to_owned(),
            protocol: protocol.to_owned(),
            base_url: base_url.to_owned(),
            model: model.to_owned(),
            ..ProviderDraft::default()
        };
        self.save_provider_draft(&draft, api_key)
    }

    /// Creates or updates a provider profile in `DeviceRoot` + shared `Secrets`.
    /// Raw API keys are wrapped in `ProviderKey` and never returned or logged.
    /// `answer_limit` is what the owner typed: the most tokens that one model answer may have,
    /// reasoning included. An answer that reaches it fails the turn. Empty keeps the limit of
    /// the profile, or [`DEFAULT_OUTPUT_TOKENS`] for a new one.
    pub fn save_provider_draft(
        &self,
        draft: &ProviderDraft,
        api_key: &str,
    ) -> Result<(), BridgeError> {
        let name = draft.name.trim();
        let api_key = api_key.trim();
        let profile_ref = ProviderProfileRef::new(name).map_err(|e| {
            BridgeError::InvalidInput(format!("invalid provider ref `{name}`: {e}"))
        })?;
        if draft.model.trim().is_empty() {
            return Err(BridgeError::InvalidInput(
                "provider model is required".to_owned(),
            ));
        }
        let mut provider = drafted_provider(draft)?;
        let saved = self
            .providers
            .list()?
            .into_iter()
            .flatten()
            .find(|p| p.binding.profile_ref == profile_ref);
        provider.output_tokens = match draft.answer_limit.trim() {
            "" => saved
                .as_ref()
                .map_or(DEFAULT_OUTPUT_TOKENS, |p| p.provider.output_tokens),
            typed => typed
                .parse()
                .ok()
                .filter(|limit| OUTPUT_TOKENS.contains(limit))
                .ok_or_else(|| {
                    BridgeError::InvalidInput(format!(
                        "answer limit must be a number from {} to {}",
                        OUTPUT_TOKENS.start(),
                        OUTPUT_TOKENS.end()
                    ))
                })?,
        };
        // A key stays only with the service that it was given for.
        let kept = saved.filter(|p| {
            let old = &p.provider;
            old.base_url == provider.base_url
                && old.protocol == provider.protocol
                && old.vendor == provider.vendor
                && old.plan == provider.plan
        });
        let key_change = if !api_key.is_empty() {
            KeyChange::Set(ProviderKey::new(api_key.to_owned()))
        } else if kept.is_some_and(|p| p.key == KeyState::Stored) {
            KeyChange::Keep
        } else if draft.key_optional {
            KeyChange::NotNeeded
        } else {
            KeyChange::Missing
        };
        let capabilities =
            Capabilities::new(Vec::new()).map_err(|e| BridgeError::InvalidInput(e.to_string()))?;
        self.providers
            .put(&profile_ref, provider, &capabilities, key_change)?;
        self.trigger_retry();
        Ok(())
    }

    /// The services that the pinned `pi-runtime` knows. Its catalog is the only one: Boki has no
    /// list of its own.
    pub async fn provider_presets(&self) -> Result<Vec<ProviderPreset>, BridgeError> {
        let (workers, pi) = self.pi_runtime()?;
        let env = device_env::of_agents(std::env::vars_os());
        let presets = workers
            .list_providers(pi, env)
            .await
            .map_err(|e| BridgeError::Bootstrap(format!("provider catalog: {e}")))?;
        Ok(presets.into_iter().map(project_preset).collect())
    }

    /// Asks the service of `draft` which models it has, through `pi-runtime`.
    pub async fn provider_models(
        &self,
        draft: &ProviderDraft,
        api_key: &str,
    ) -> Result<Vec<ProviderModel>, BridgeError> {
        let provider = drafted_provider(draft)?;
        let (workers, pi) = self.pi_runtime()?;
        let scratch = create_probe_dir(&self.device_dir)?;
        let env = device_env::of_agents(std::env::vars_os());
        let api_key = api_key.trim();
        let key = (!api_key.is_empty()).then(|| ProviderKey::new(api_key.to_owned()));
        let models = workers
            .list_models(pi, scratch.0.clone(), provider, key, env)
            .await
            .map_err(|e| BridgeError::Bootstrap(format!("model list: {e}")))?;
        Ok(models
            .into_iter()
            .map(|model| ProviderModel {
                id: model.id.into(),
                protocols: model
                    .recommended
                    .into_iter()
                    .chain(model.native_apis)
                    .map(protocol_slug)
                    .collect(),
            })
            .collect())
    }

    /// The worker, and the `pi-runtime` that it runs models with.
    fn pi_runtime(&self) -> Result<(Workers, PathBuf), BridgeError> {
        let workers = self.workers.lock().ok().and_then(|guard| guard.clone());
        let pi = self.account_candidates.lock().ok().and_then(|candidates| {
            let mut candidates = candidates.iter();
            let pi = candidates.find(|c| c.brain.descriptor().id.as_str() == "pi")?;
            pi.executable.clone()
        });
        workers
            .zip(pi)
            .ok_or_else(|| BridgeError::Bootstrap("pi-runtime is not on this device".to_owned()))
    }

    /// Removes a configured provider profile and its secret entry.
    pub fn remove_provider(&self, name: &str) -> Result<bool, BridgeError> {
        let profile_ref = ProviderProfileRef::new(name.trim()).map_err(|e| {
            BridgeError::InvalidInput(format!("invalid provider ref `{}`: {e}", name.trim()))
        })?;
        Ok(self.providers.remove(&profile_ref)?)
    }

    /// Validates, hashes, and pins a local skill directory under `id`.
    pub fn pin_skill(&self, id: &str, path: &Path) -> Result<(), BridgeError> {
        let skill_id = SkillId::new(id.trim()).map_err(|e| {
            BridgeError::InvalidInput(format!("invalid skill id `{}`: {e}", id.trim()))
        })?;
        self.skills.pin(skill_id.clone(), path)?;
        let canonical = match path.canonicalize() {
            Ok(p) => p,
            Err(err) => {
                self.skills.remove(&skill_id);
                return Err(BridgeError::Io(err));
            }
        };
        if let Err(err) = self
            .pinned_skills
            .insert(skill_id.as_str().to_owned(), canonical)
        {
            self.skills.remove(&skill_id);
            return Err(err);
        }
        self.trigger_retry();
        Ok(())
    }

    /// Unpins a local skill by `id`.
    pub fn remove_skill(&self, id: &str) -> Result<bool, BridgeError> {
        let skill_id = SkillId::new(id.trim()).map_err(|e| {
            BridgeError::InvalidInput(format!("invalid skill id `{}`: {e}", id.trim()))
        })?;
        let removed_mem = self.skills.remove(&skill_id);
        let removed_disk = self.pinned_skills.remove(skill_id.as_str())?;
        Ok(removed_mem || removed_disk)
    }

    pub(crate) fn announce_tools(&self, changed: Option<(&str, bool)>) -> Result<(), BridgeError> {
        let handles = self
            .runtime_handles
            .lock()
            .map_err(|_| BridgeError::Bootstrap("Device unavailable".into()))?;
        if let Some(device) = handles.as_ref().and_then(|r| r.device.as_ref()) {
            if let Some((id, add)) = changed {
                if add {
                    device
                        .toolsets
                        .add_remote(self.remote_mcp.clone(), remote_tool(id)?)
                        .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
                } else {
                    device
                        .toolsets
                        .remove(id)
                        .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
                }
            }
            let intro = device
                .introduction
                .clone()
                .with_toolsets(&device.toolsets)
                .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
            device.transport.introduce(intro);
        }
        self.trigger_retry();
        Ok(())
    }

    /// Previews and atomically installs an Agent Plugins 1.1.0 directory using digest verification.
    pub fn install_plugin(&self, path: &Path) -> Result<Vec<String>, BridgeError> {
        let preview = self.plugins.preview(path)?;
        if preview
            .mcp_servers
            .iter()
            .any(|m| reserved_toolset(m.id.as_str()))
        {
            return Err(BridgeError::InvalidInput("Toolset ID is reserved".into()));
        }
        let outcome = self.plugins.install(path, &preview.digest)?;
        self.announce_tools(None)?;
        let diagnostics: Vec<String> = outcome
            .diagnostics
            .into_iter()
            .map(|d| format!("{:?}: {} — {}", d.kind, d.item, d.message))
            .collect();
        if let Ok(mut map) = self.plugin_diagnostics.lock() {
            map.insert(outcome.plugin.manifest.name, diagnostics.clone());
        }
        Ok(diagnostics)
    }

    /// Removes an installed plugin along with its copied skills and registered remote MCP servers.
    pub fn remove_plugin(&self, name: &str) -> Result<bool, BridgeError> {
        let trimmed = name.trim();
        let removed = self.plugins.remove(trimmed)?;
        self.announce_tools(None)?;
        if removed && let Ok(mut map) = self.plugin_diagnostics.lock() {
            map.remove(trimmed);
        }
        Ok(removed)
    }

    /// Registers a remote `streamable-http` MCP server (zero fixed headers per ADR-0013). A name
    /// that is in use is refused: bots and allowed tools are bound to what it stands for.
    pub fn add_remote_mcp(
        &self,
        name: &str,
        url: &str,
        bearer_token: Option<&str>,
    ) -> Result<(), BridgeError> {
        let id = name.trim();
        let url = url.trim();
        if id.is_empty() {
            return Err(BridgeError::InvalidInput(
                "MCP server name is required".to_owned(),
            ));
        }
        if url.is_empty() {
            return Err(BridgeError::InvalidInput(
                "MCP server URL is required".to_owned(),
            ));
        }
        let (auth, secret_change) = match bearer_token.map(str::trim).filter(|t| !t.is_empty()) {
            Some(token) => (
                RemoteAuth::BearerToken,
                RemoteSecretChange::Set(RemoteSecret::new(token.to_owned())),
            ),
            None => (RemoteAuth::None, RemoteSecretChange::Clear),
        };
        let spec = RemoteSpec {
            name: id.to_owned(),
            url: url.to_owned(),
            auth,
            headers: BTreeMap::new(),
        };
        remote_tool(id)?;
        if reserved_toolset(id)
            || self
                .plugins
                .list()
                .iter()
                .any(|p| p.mcp_servers.iter().any(|m| m.id.as_str() == id))
        {
            return Err(BridgeError::InvalidInput(MCP_NAME_TAKEN.into()));
        }
        if self.remote_mcp.get_server(id)?.is_some() {
            return Err(BridgeError::InvalidInput(MCP_NAME_TAKEN.into()));
        }
        self.remote_mcp.put_server(id, spec, secret_change)?;
        if let Err(e) = self.announce_tools(Some((id, true))) {
            self.remote_mcp.remove_server(id)?;
            return Err(e);
        }
        Ok(())
    }

    /// Replaces the token of a server that the user added. Its name and address stay, and with
    /// them what bots may use and what is always allowed.
    pub fn set_mcp_token(&self, id: &str, token: &str) -> Result<(), BridgeError> {
        let server = self
            .remote_mcp
            .get_server(id)?
            .ok_or_else(|| RemoteError::UnknownServer(id.to_owned()))?;
        let auth = match server.auth {
            RemoteAuth::None | RemoteAuth::BearerToken => RemoteAuth::BearerToken,
            RemoteAuth::ApiKey { .. } => server.auth,
            RemoteAuth::OAuth { .. } => {
                return Err(BridgeError::InvalidInput(
                    "This service signs in on its own page".into(),
                ));
            }
        };
        let spec = RemoteSpec {
            name: server.name,
            url: server.url,
            auth,
            headers: BTreeMap::new(),
        };
        let secret = RemoteSecretChange::Set(RemoteSecret::new(token.trim()));
        self.remote_mcp.put_server(id, spec, secret)?;
        self.announce_tools(None)
    }

    /// Connects to a server to read which tools it has, then lets go of it. The connections of
    /// running tasks stay as they are.
    pub async fn mcp_tools(&self, id: &str) -> Result<Vec<McpTool>, McpProblem> {
        #[derive(serde::Deserialize)]
        struct Known {
            name: String,
            #[serde(default)]
            description: Option<String>,
        }
        let limits = gateway::Limits {
            time: Duration::from_secs(20),
            ..Default::default()
        };
        let server = tokio::time::timeout(limits.time, self.remote_mcp.connect(id, limits))
            .await
            .map_err(|_| McpProblem::Unreachable)?
            .map_err(|err| {
                log::warn!("tools of `{id}`: {err}");
                mcp_problem(&err)
            })?;
        let tools = gateway::Tools::listed(&*server).tools;
        server.close().await;
        let tools: Vec<Known> = serde_json::from_str(&tools).map_err(|err| {
            log::warn!("tools of `{id}`: {err}");
            McpProblem::Other
        })?;
        Ok(tools
            .into_iter()
            .map(|tool| McpTool {
                name: tool.name.into(),
                about: tool
                    .description
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
                    .into(),
            })
            .collect())
    }

    /// Removes a remote MCP server, its secret, and its URL-bound allowlist entries.
    pub fn remove_remote_mcp(&self, name: &str) -> Result<bool, BridgeError> {
        if self
            .plugins
            .list()
            .iter()
            .any(|p| p.mcp_servers.iter().any(|m| m.id.as_str() == name.trim()))
        {
            return Err(BridgeError::InvalidInput(
                "Remove the owning plugin in Plugins".into(),
            ));
        }
        let removed = self.remote_mcp.remove_server(name.trim())?;
        if removed {
            self.announce_tools(Some((name.trim(), false)))?;
        }
        Ok(removed)
    }

    /// Adds `(canonical_server_url, tool_name)` to the device-local ADR-0013 allowlist.
    pub fn allow_mcp_tool(&self, server_url: &str, tool_name: &str) -> Result<(), BridgeError> {
        self.remote_mcp.allow(server_url.trim(), tool_name.trim())?;
        Ok(())
    }

    /// Removes `(canonical_server_url, tool_name)` from the device-local ADR-0013 allowlist.
    pub fn revoke_mcp_tool(&self, server_url: &str, tool_name: &str) -> Result<bool, BridgeError> {
        Ok(self
            .remote_mcp
            .revoke(server_url.trim(), tool_name.trim())?)
    }

    pub fn tenant_id(&self) -> &TenantId {
        &self.config.tenant_id
    }

    pub fn storage_root(&self) -> &Path {
        &self.config.storage_root
    }

    pub fn host_keys(&self) -> &Arc<HostKeys> {
        &self.host_keys
    }

    pub fn remote_service(&self) -> &MobileRemoteService {
        &self.remote
    }

    pub fn remote_handler(&self) -> &Arc<HostRemoteHandler> {
        &self.remote_handler
    }

    pub fn paired_phone_ids(&self) -> Vec<String> {
        self.phones.list().into_iter().map(|p| p.phone_id).collect()
    }

    /// Returns count of listening TCP sockets (`loopback` + `LAN/Tailnet Direct`).
    /// Outbound Relay opens `0` listening ports.
    pub fn listening_port_count(&self) -> u16 {
        u16::from(self.remote.view().enabled)
            + u16::from(self.lan_direct_active.load(Ordering::Relaxed))
    }

    /// Opt-in enabling of the `127.0.0.1` loopback listener for user-owned HTTPS/WSS tunnels.
    pub async fn enable_remote(&self) -> Result<SocketAddr, ListenerError> {
        self.remote.enable().await
    }

    /// Disables only the `127.0.0.1` loopback listener while keeping Relay / Direct active.
    pub async fn disable_loopback(&self) {
        self.remote.disable_loopback().await;
    }

    /// Disables loopback listener, Relay, and LAN Direct, and disconnects all active phone sessions.
    pub async fn disable_remote(&self) {
        self.relay_active.store(false, Ordering::Relaxed);
        self.lan_direct_active.store(false, Ordering::Relaxed);
        self.remote.disable().await;
    }

    /// Connects this Host outbound to a P5 Relay room and returns a state observer.
    pub async fn enable_relay(
        &self,
        relay_url: &str,
        allow_loopback: bool,
    ) -> Result<watch::Receiver<RelayConnectionState>, ListenerError> {
        let mut cfg = RelayConfig::new(relay_url, self.host_sign_key.clone());
        cfg.allow_loopback_relay = allow_loopback;
        let rx = self.remote.enable_relay(cfg).await?;
        self.relay_active.store(true, Ordering::Relaxed);
        Ok(rx)
    }

    /// Disconnects the outbound Host Relay connector.
    pub async fn disable_relay(&self) {
        self.relay_active.store(false, Ordering::Relaxed);
        self.remote.disable_relay().await;
    }

    /// Leaves `Superseded` standby (or `Offline`) and reconnects to the Relay room.
    pub fn resume_relay(&self) -> Result<(), ListenerError> {
        self.remote.resume_relay()
    }

    /// Current Host Relay connection lifecycle state.
    pub fn relay_state(&self) -> RelayConnectionState {
        self.remote.relay_state()
    }

    /// Subscribes to Host Relay connection state changes.
    pub fn subscribe_relay_state(&self) -> watch::Receiver<RelayConnectionState> {
        self.remote.subscribe_relay_state()
    }

    /// Opt-in `LAN / Tailnet Direct` `/remote/v1/ws`-only listener (default OFF).
    pub async fn enable_lan_direct(
        &self,
        config: LanDirectConfig,
    ) -> Result<Option<SocketAddr>, ListenerError> {
        let bound = self.remote.enable_lan_direct(config).await?;
        self.lan_direct_active
            .store(bound.is_some(), Ordering::Relaxed);
        Ok(bound)
    }

    /// Stops the `LAN / Tailnet Direct` listener and clears advertised routes.
    pub async fn disable_lan_direct(&self) {
        self.lan_direct_active.store(false, Ordering::Relaxed);
        self.remote.disable_lan_direct().await;
    }

    /// Currently advertised direct-connect route candidates.
    pub fn lan_direct_routes(&self) -> Vec<DirectRoute> {
        self.remote.lan_direct_routes()
    }

    /// Generates a pairing QR bound to `host_url` without invalidating on `429` flood traffic.
    pub fn start_pairing(&self, host_url: &str) -> Result<ActivePairingView, ListenerError> {
        self.remote.start_pairing(host_url)
    }

    /// Revokes `phone_id` through `PhoneCommitCoordinator` + `<root>/remote/revocations.json`.
    pub async fn revoke_phone(&self, phone_id: &str) -> Result<RevocationRecord, ListenerError> {
        self.remote.revoke_phone(phone_id).await
    }

    /// Submits an owner message durably through `Turns::say` and triggers `Turns::advance`.
    pub async fn submit_owner_message(
        &self,
        thread_id: &str,
        request_key: &str,
        message_key: Option<&str>,
        text: &str,
        now_ms: u64,
    ) -> Result<String, BridgeError> {
        let _permit = self
            .remote_handler
            .admission
            .try_read()
            .map_err(|_| BridgeError::Bootstrap("Maintenance in progress".into()))?;
        if crate::managed::owns(thread_id) {
            return Err(BridgeError::InvalidInput(
                "Start Code tasks from the board.".into(),
            ));
        }
        self.look_when_nothing_answers(thread_id).await?;
        let news = self.code_news(thread_id).await;
        let host = &self.remote_handler;
        let code = news.as_ref();
        let turn = host
            .submit_owner_message_inner(thread_id, request_key, message_key, text, now_ms, code)
            .await?;
        if let Some(news) = news
            && let Ok(of) = BotTurnId::new(turn.as_str())
        {
            let bots = host.turns.bots();
            let kept = host.board.code_news_sent(bots, news, of, request_key).await;
            if let Err(why) = kept {
                log::warn!("The Chief will hear the numbers of Code again: {why}");
            }
        }
        Ok(turn)
    }

    /// Nothing here may hold up the message or keep it from going.
    #[cfg(target_os = "macos")]
    async fn code_news(&self, thread_id: &str) -> Option<board::CodeNews> {
        use std::time::Duration;
        let host = &self.remote_handler;
        let id = ThreadId::new(thread_id).ok()?;
        let start = tokio::time::Instant::now();
        let until = start + Duration::from_secs(3);
        let chief = tokio::time::timeout_at(until, async {
            let seen = host.views.thread(&host.tenant, &host.owner_id, &id);
            let thread = seen.await.ok()?.thread;
            let bot = thread.is_main().then(|| thread.bot().clone())?;
            host.board.is_chief_of_all(&bot).await.ok()?.then_some(bot)
        });
        let bot = chief.await.ok()??;
        let news = async {
            // The rest of the time is for what the Chief has heard before.
            let looked = start + Duration::from_millis(2500);
            let code = self.managed.waits_for_chief(&self.app.runs, looked).await;
            let Some(code) = code.map_err(|_| ())? else {
                return Ok(None);
            };
            let news = host.board.code_news(host.turns.bots(), &bot, code).await;
            news.map_err(|_| ())
        };
        let news = tokio::time::timeout_at(until, news).await;
        let news: Result<_, ()> = news.map_err(|_| ()).flatten();
        news.unwrap_or_else(|()| Some(board::CodeNews::unknown(&bot)))
    }

    #[cfg(not(target_os = "macos"))]
    async fn code_news(&self, _: &str) -> Option<board::CodeNews> {
        None
    }

    /// Cancels an active or queued turn through `Intent::CancelTurn` and `Turns::advance`.
    /// Returns `"cancelled"` or `"already_settled"`.
    pub async fn cancel_turn(&self, thread_id: &str, turn_id: &str) -> Result<String, BridgeError> {
        let (_turn, outcome) = self
            .remote_handler
            .cancel_turn_inner(thread_id, Some(turn_id))
            .await?;
        Ok(outcome.to_owned())
    }

    /// Queries the Host-side `0..=1` head [`PendingApproval`] for `run`.
    pub async fn pending_approval(
        &self,
        run: &RunId,
    ) -> Result<Option<PendingApproval>, StoreError> {
        self.app
            .runs
            .pending_approval(&self.config.tenant_id, run)
            .await
    }

    /// Commits a Host-side decision on `approval_id` atomically via `byok_store::runs::tell`.
    pub async fn decide_approval(
        &self,
        attempt: &AttemptId,
        approval_id: &str,
        verdict: ApprovalVerdict,
        now_ms: u64,
    ) -> Result<Applied, ApprovalError> {
        #[cfg(target_os = "macos")]
        let _code_authorization = if matches!(verdict, ApprovalVerdict::Approve) {
            self.managed
                .approval(attempt.as_str())
                .await
                .map_err(|error| StoreError::Backend(Box::new(error)))?
        } else {
            None
        };
        self.app
            .runs
            .decide_approval(
                &self.config.tenant_id,
                attempt,
                approval_id,
                verdict,
                now_ms,
            )
            .await
    }

    /// Resolves a thread-bound approval atomically in SQLite via `Views::attempt` and
    /// `Runs::decide_approval`.
    pub async fn decide_thread_approval(
        &self,
        thread_id: &str,
        approval_id: &str,
        approve: bool,
        choice_label: &str,
    ) -> Result<(), BridgeError> {
        let tid = ThreadId::new(thread_id).map_err(|e| {
            BridgeError::InvalidInput(format!("invalid thread id `{thread_id}`: {e}"))
        })?;
        let attempt = self
            .views
            .attempt(&self.config.tenant_id, &self.owner_id, &tid)
            .await?
            .ok_or_else(|| BridgeError::Bootstrap("thread has no active attempt".to_owned()))?;
        let verdict = if approve {
            ApprovalVerdict::Approve
        } else {
            ApprovalVerdict::Reject { reason: None }
        };
        let now_ms = self.app.environment.now();
        let _applied = self
            .decide_approval(&attempt, approval_id, verdict, now_ms)
            .await?;
        let turn_id = self
            .views
            .thread(&self.config.tenant_id, &self.owner_id, &tid)
            .await
            .ok()
            .and_then(|tv| tv.thread.running().map(|r| r.turn.as_str().to_owned()));
        if let Some(turn_id) = turn_id {
            self.remote_handler.record_live_step(
                &turn_id,
                if approve {
                    "Approval granted".to_owned()
                } else {
                    "Approval rejected".to_owned()
                },
                Some(format!("{approval_id} -> {choice_label}")),
            );
        } else {
            self.remote_handler.bump_and_notify();
        }
        Ok(())
    }

    /// Returns a complete snapshot combining SQLite `Views`, `Runs` approvals, live progress,
    /// and remote service status.
    pub async fn memory(
        &self,
        bot: &str,
        query: &str,
    ) -> Result<Vec<(String, String)>, BridgeError> {
        use byok_device::memory::{MemoryIndex, list_memory_files};
        let id = BotId::new(bot).map_err(|e| BridgeError::InvalidInput(e.to_string()))?;
        if self
            .turns
            .profile(self.tenant_id(), &id)
            .await?
            .is_none_or(|p| p.owner != self.owner_id)
        {
            return Err(BridgeError::InvalidInput("Unknown bot".into()));
        }
        let agent = byok_kernel::AgentId::new(id.as_str())
            .map_err(|e| BridgeError::InvalidInput(e.to_string()))?;
        let path = self.device_dir.join("agents").join(agent.as_str());
        let index = MemoryIndex::new(
            self.device_dir.join("memory-index").join(agent.as_str()),
            self.tenant_id().to_string(),
            agent.to_string(),
        );
        let query = query.to_owned();
        let base = self.device_dir.clone();
        tokio::task::spawn_blocking(move || -> io::Result<_> {
            let home = match Directory::open(&base)?
                .open_dir(Path::new("agents"))
                .and_then(|d| d.open_dir(Path::new(agent.as_str())))
            {
                Ok(home) => home,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
                Err(e) => return Err(e),
            };
            if query.trim().is_empty() {
                let files = list_memory_files(&home, &path)?;
                return Ok(files.into_iter().map(|f| (f.path, f.content)).collect());
            }
            let hits = index.search(&home, &path, None, &query, 20)?;
            Ok(hits.into_iter().map(|h| (h.path, h.snippet)).collect())
        })
        .await
        .map_err(|e| BridgeError::Bootstrap(e.to_string()))?
        .map_err(Into::into)
    }

    /// Copies `files` into the home of the bot of `thread`, where all its agents start, and tells
    /// the paths from there. All of them are kept, or none.
    pub async fn keep_files(
        &self,
        thread: &str,
        files: Vec<PathBuf>,
    ) -> Result<Vec<String>, String> {
        let thread = ThreadId::new(thread).map_err(|e| e.to_string())?;
        let view = self
            .views
            .thread(&self.config.tenant_id, &self.owner_id, &thread)
            .await
            .map_err(|e| e.to_string())?;
        let home = Path::new("agents").join(view.thread.bot().as_str());
        let base = self.device_dir.clone();
        tokio::task::spawn_blocking(move || {
            let shelf = Directory::open(&base)
                .and_then(|base| base.create_dir_all(&home.join(attachments::SHELF)))
                .map_err(|e| e.to_string())?;
            attachments::keep(&shelf, &files)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// A writer waits for accepted commands and scheduler work, then excludes new mutations.
    pub async fn pause_for_update(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.remote_handler.admission.clone().write_owned().await
    }

    pub(crate) async fn stop_feishu_routes(&self) -> Result<(), board::ChannelError> {
        let _lock = self.route_lock.lock().await;
        let messaging = self.messaging();
        let owner = &self.owner_id;
        let list = Coordinator {
            board: &self.seat.board,
            turns: &self.turns,
            owner,
            now: self.app.environment.now(),
        }
        .roster()
        .await?;
        for bot in list {
            let id = BotId::new(bot.id).map_err(|_| board::ChannelError::NotFound)?;
            if messaging
                .allowed(self.tenant_id(), &id)
                .await?
                .is_some_and(|r| r.platform == "feishu")
            {
                messaging
                    .disallow(self.tenant_id(), owner, &id)
                    .await
                    .map_err(|_| {
                        board::ChannelError::Conflict("Could not revoke forwarding".into())
                    })?;
            }
        }
        self.remote_handler.bump_and_notify();
        Ok(())
    }

    pub async fn set_suggestions(&self, enabled: bool) -> Result<(), board::ChannelError> {
        self.seat.board.suggest.store(enabled, Ordering::Release);
        Ok(())
    }
    pub async fn board_action(&self, action: BoardAction) -> Result<String, board::ChannelError> {
        let _permit = self
            .remote_handler
            .admission
            .try_read()
            .map_err(|_| board::ChannelError::Conflict("Maintenance in progress".into()))?;
        let _profile = if matches!(action, BoardAction::Bot { .. }) {
            Some(self.seat.board.profile_lock.lock().await)
        } else {
            None
        };
        if let BoardAction::Manage(
            board::Control::Feishu {
                bot,
                recipient: Some(_),
            }
            | board::Control::Robot { bot, .. },
        ) = &action
            && crate::messenger::is_room(bot)
        {
            return Err(board::ChannelError::Conflict(
                "A chat room cannot forward to another address.".into(),
            ));
        }
        let _route = if matches!(
            action,
            BoardAction::Manage(board::Control::Feishu { .. } | board::Control::Robot { .. })
        ) {
            let lock = self.route_lock.lock().await;
            self.seat
                .board
                .reconcile_route(&self.messaging_keys, &self.messaging())
                .await?;
            Some(lock)
        } else {
            None
        };
        if let BoardAction::Manage(board::Control::Robot { bot, config }) = &action {
            let id = BotId::new(bot).map_err(|_| board::ChannelError::NotFound)?;
            if self
                .turns
                .profile(self.tenant_id(), &id)
                .await?
                .is_none_or(|p| p.owner != self.owner_id)
            {
                return Err(board::ChannelError::NotFound);
            }
            config
                .connect(
                    &self.messaging_keys,
                    &self.messaging(),
                    &self.seat.board,
                    &self.owner_id,
                    &id,
                )
                .await?;
            self.remote_handler.bump_and_notify();
            return Ok(bot.clone());
        }
        if let BoardAction::Manage(board::Control::Feishu { bot, .. }) = &action {
            let id = BotId::new(bot).map_err(|_| board::ChannelError::NotFound)?;
            if let Some(old) = self.messaging().allowed(self.tenant_id(), &id).await?
                && matches!(old.platform.as_str(), "WeCom" | "DingTalk")
            {
                self.seat.board.remember_route(&id, &old.target).await?;
            }
        }
        if let BoardAction::Manage(board::Control::Tool {
            id,
            url,
            attach: true,
            ..
        }) = &action
            && !(if id == outlook::ID {
                outlook::enabled(&self.messaging_keys, url)
            } else {
                !reserved_toolset(id)
                    && self
                        .remote_mcp
                        .get_server(id)
                        .map_err(|e| board::ChannelError::InvalidParams(e.to_string()))?
                        .is_some_and(|s| s.url == *url)
            })
        {
            return Err(board::ChannelError::NotFound);
        }
        let chosen = match &action {
            BoardAction::Manage(
                board::Control::TaskModel { provider, .. }
                | board::Control::Model { provider, .. }
                | board::Control::SpecialistModel { provider, .. }
                | board::Control::ChiefModel { provider, .. },
            ) => provider.as_deref(),
            BoardAction::Manage(board::Control::LeadModel { choice, .. }) => {
                choice.as_ref().map(|c| c.provider.as_str())
            }
            _ => None,
        };
        if let Some(name) = chosen
            && let Err(reason) = self.seat.seat(Some(name))?
        {
            return Err(board::ChannelError::InvalidParams(reason));
        }
        if let BoardAction::Manage(board::Control::Effort {
            bot,
            choice: Some(choice),
        }) = &action
        {
            let id = BotId::new(bot).map_err(|_| board::ChannelError::NotFound)?;
            let own = self.seat.preferred(&id).await?;
            let refused = match self.seat.seat(own.as_deref())? {
                Ok(seat) if seat.provider == choice.provider => seat.effort(&choice.level).err(),
                Ok(_) => Some("This bot’s model has changed. Choose the effort again.".to_owned()),
                Err(reason) => Some(reason),
            };
            if let Some(reason) = refused {
                return Err(board::ChannelError::InvalidParams(reason));
            }
        }
        let retry = matches!(
            action,
            BoardAction::Manage(
                board::Control::LeadModel { .. }
                    | board::Control::Effort { .. }
                    | board::Control::TaskModel { .. }
                    | board::Control::SpecialistModel { .. }
                    | board::Control::ChiefModel { .. }
                    | board::Control::Model { .. }
                    | board::Control::Tool { .. }
            )
        );
        let id = Coordinator {
            board: &self.seat.board,
            turns: &self.turns,
            owner: &self.owner_id,
            now: self.app.environment.now(),
        }
        .apply(action)
        .await?;
        if _route.is_some() {
            self.seat
                .board
                .reconcile_route(&self.messaging_keys, &self.messaging())
                .await?;
        }
        if retry {
            self.trigger_retry()
        }
        self.wake_tx.notify_one();
        self.remote_handler.bump_and_notify();
        Ok(id)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn code_dependencies(&self) -> crate::tasks::Dependencies {
        self.tasks.dependencies().clone()
    }

    /// Local remote names for a folder the desktop owner is registering.
    pub async fn project_remotes(&self, folder: &str) -> Result<Vec<String>, TaskError> {
        self.tasks.remotes(folder).await
    }

    /// Only the local desktop command palette reads this index.
    pub async fn search_code_tasks(&self) -> Result<Vec<crate::tasks::TaskSearchItem>, TaskError> {
        self.tasks.search().await
    }

    pub async fn preview_project(
        &self,
        folder: &str,
        remote: Option<&str>,
        target: Option<&str>,
    ) -> Result<crate::tasks::Project, TaskError> {
        self.tasks.preview(folder, remote, target).await
    }

    /// Desktop-only recovery handle, also available when GitHub cannot be reached.
    pub async fn active_code_tasks(&self) -> Result<Vec<crate::managed::Active>, TaskError> {
        #[cfg(target_os = "macos")]
        return self.managed.active().await;
        #[cfg(not(target_os = "macos"))]
        Ok(vec![])
    }

    /// What in Code is unknown or has failed and waits for the user, for the Inbox there.
    pub async fn waiting_code_tasks(&self) -> Result<Vec<crate::managed::Waiting>, TaskError> {
        #[cfg(target_os = "macos")]
        return self.managed.waiting(&self.app.runs).await;
        #[cfg(not(target_os = "macos"))]
        Ok(vec![])
    }

    /// The pause, when Boki may begin something by itself in any project and is not held back. Also
    /// available when GitHub cannot be reached.
    pub async fn may_begin(&self) -> Result<Option<crate::tasks::Switch>, TaskError> {
        #[cfg(target_os = "macos")]
        return self.tasks.may_begin().await;
        #[cfg(not(target_os = "macos"))]
        Ok(None)
    }

    /// Offline review recovery is local to this Host. No task, output or model input leaves it.
    pub fn review_recovery(
        &self,
        action: crate::managed::ReviewRecovery,
    ) -> Result<Option<crate::managed::ReviewHandle>, TaskError> {
        #[cfg(target_os = "macos")]
        return self.managed.review_recovery(action);
        #[cfg(not(target_os = "macos"))]
        {
            let _ = action;
            Ok(None)
        }
    }

    pub async fn manage(
        &self,
        task: &str,
        revision: u64,
        action: crate::managed::Action,
    ) -> Result<Option<crate::managed::Report>, TaskError> {
        #[cfg(target_os = "macos")]
        {
            let _permit = self
                .remote_handler
                .admission
                .try_read()
                .map_err(|_| TaskError::Updating)?;
            let host = self.code_host();
            self.managed.manage(&host, task, revision, action).await
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (task, revision, action);
            Err(TaskError::Refused("Managed Code needs hc on macOS."))
        }
    }

    /// What the work on a task is worth and what is missing. For the window of this computer alone.
    pub async fn work(
        &self,
        task: &str,
        action: crate::managed::WorkAction,
    ) -> Result<crate::managed::Work, TaskError> {
        #[cfg(target_os = "macos")]
        {
            let _permit = self
                .remote_handler
                .admission
                .try_read()
                .map_err(|_| TaskError::Updating)?;
            self.managed.work(self, task, action).await
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (task, action);
            Err(TaskError::Refused("Managed Code needs hc on macOS."))
        }
    }

    /// Screenshot evidence for the desktop only. No filesystem path is accepted.
    #[cfg(target_os = "macos")]
    pub async fn screenshot(
        &self,
        task: &str,
        evidence: Option<&str>,
        original: bool,
    ) -> Result<Option<crate::managed::Picture>, TaskError> {
        self.managed.screenshot(task, evidence, original).await
    }

    /// The end of what a check of the task printed, or what a reviewer said. For the window of this
    /// computer alone.
    pub async fn check_output(&self, task: &str, evidence: &str) -> Result<String, TaskError> {
        #[cfg(target_os = "macos")]
        return self.managed.output(task, evidence).await;
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (task, evidence);
            Err(TaskError::Refused("Managed Code needs hc on macOS."))
        }
    }

    /// What the user has set for a project. For the window of this computer alone.
    pub async fn project_rules(
        &self,
        project: &str,
    ) -> Result<crate::tasks::StoredRules, TaskError> {
        self.tasks.dependencies().readable().await?;
        self.tasks.rules(project).await
    }

    /// For the window of this computer alone.
    pub async fn task_command(&self, command: TaskCommand) -> Result<TaskDone, TaskError> {
        let _permit = self
            .remote_handler
            .admission
            .try_read()
            .map_err(|_| TaskError::Updating)?;
        let now = self.app.environment.now();
        #[cfg(target_os = "macos")]
        let _guard = self.managed.before_change(&command.action).await?;
        let done = self.tasks.command(command, now).await;
        #[cfg(target_os = "macos")]
        if done.is_ok() {
            self.managed.look_anew();
        }
        done
    }

    /// For the window of this computer alone.
    pub async fn tasks(&self, query: TaskQuery) -> Result<TaskView, TaskError> {
        #[cfg(target_os = "macos")]
        return self.managed.project(query).await;
        #[cfg(not(target_os = "macos"))]
        self.tasks.view(query).await
    }

    /// Where the owner's inbox stands now, for [`Self::inbox_since`] to go on from.
    pub async fn inbox_head(&self) -> Result<u64, StoreError> {
        Outbox::new(self.store.clone())
            .initial_cursor(&self.config.tenant_id, &self.owner_id)
            .await
    }

    /// The inbox entries that changed after `cursor`, oldest change first, and where the inbox
    /// stands then. [`Board::inbox`](crate::board::Board) has the oldest open entries alone, so a
    /// new one can be missing there.
    pub async fn inbox_since(&self, mut cursor: u64) -> Result<(u64, Vec<OutboxItem>), StoreError> {
        use byok_bot_collaboration::rules::Subject;
        let _permit = self.remote_handler.admission.try_read().ok();
        let can_mark = _permit.is_some();
        let now = self.app.environment.now();
        let outbox = Outbox::new(self.store.clone());
        let (tenant, owner) = (self.config.tenant_id.clone(), self.owner_id.clone());
        let host = tokio::runtime::Handle::current();
        // The compiler cannot prove the future of the SDK's `Outbox::sync` to be `Send`, which a
        // task needs, so it stays on one thread.
        tokio::task::spawn_blocking(move || {
            host.block_on(async {
                let mut changed = Vec::new();
                loop {
                    let page = outbox.sync(&tenant, &owner, cursor, PAGE_MAX).await?;
                    if page.items.is_empty() {
                        return Ok((cursor, changed));
                    }
                    cursor = page.next_cursor;
                    for item in page.items {
                        if crate::managed::owns(item.thread.as_str()) {
                            if can_mark
                                && matches!(
                                    item.subject,
                                    Subject::Answer { .. } | Subject::Failed { .. }
                                )
                            {
                                let _ = outbox.mark_seen(&tenant, &owner, &item.subject, now).await;
                            }
                            continue;
                        }
                        changed.push(item);
                    }
                }
            })
        })
        .await
        .map_err(|err| StoreError::Backend(err.into()))?
    }

    async fn retire_managed_outbox(&self) {
        use byok_bot_collaboration::rules::Subject;
        let Ok(_permit) = self.remote_handler.admission.try_read() else {
            return;
        };
        let outbox = Outbox::new(self.store.clone());
        let (tenant, owner) = (&self.config.tenant_id, &self.owner_id);
        loop {
            let mut retired = false;
            let Ok(items) = outbox.open(tenant, owner, PAGE_MAX).await else {
                return;
            };
            let now = self.app.environment.now();
            for item in items {
                if crate::managed::owns(item.thread.as_str())
                    && matches!(
                        item.subject,
                        Subject::Answer { .. } | Subject::Failed { .. }
                    )
                {
                    retired |= outbox
                        .mark_seen(tenant, owner, &item.subject, now)
                        .await
                        .unwrap_or(false);
                }
            }
            if !retired {
                return;
            }
        }
    }

    /// The owner read this chat: what only tells them something there waits for them no more. What
    /// asks them something stays until they decide.
    pub async fn read_chat(&self, thread: &str) -> Result<(), StoreError> {
        use byok_bot_collaboration::rules::Subject;
        let Ok(_permit) = self.remote_handler.admission.try_read() else {
            return Ok(());
        };
        let outbox = Outbox::new(self.store.clone());
        let (tenant, owner) = (&self.config.tenant_id, &self.owner_id);
        // A page has the oldest entries, so the ones read make room for the next.
        loop {
            let mut read = false;
            for item in outbox.open(tenant, owner, PAGE_MAX).await? {
                if item.thread.as_str() == thread
                    && matches!(
                        item.subject,
                        Subject::Answer { .. } | Subject::Failed { .. }
                    )
                {
                    let now = self.app.environment.now();
                    read |= outbox.mark_seen(tenant, owner, &item.subject, now).await?;
                }
            }
            if !read {
                return Ok(());
            }
        }
    }

    pub async fn snapshot(&self) -> Result<HostUiSnapshot, StoreError> {
        self.retire_managed_outbox().await;
        let ws = self.remote_handler.project_workspace(true, true).await?;
        let thread_info = ws
            .threads
            .iter()
            .map(|t| (t.id.clone(), t.info.clone()))
            .collect();
        let thread_bots = ws
            .threads
            .iter()
            .map(|t| (t.id.clone(), t.bot.clone()))
            .collect();
        let threads = ws
            .threads
            .into_iter()
            .map(|t| HostThreadSnapshot {
                id: t.id,
                title: t.title,
                subtitle: t.subtitle,
                is_main: t.is_main,
                status_slug: t.status_slug,
                needs_you_reason: t.needs_you_reason,
                review_seq: t.review_seq,
                unread: t.unread,
                active_turn_id: t.active_turn_id,
                runtime_label: t.runtime_label,
                tool_gate_supported: t.tool_gate_supported,
            })
            .collect();
        let messages = ws
            .messages
            .into_iter()
            .map(|m| HostMessageSnapshot {
                key: m.key,
                thread_id: m.thread_id,
                request_key: m.request_key,
                turn_id: m.turn_id,
                author_kind: m.author_kind,
                text: m.text,
                delivery_note: m.delivery_note,
                coalesced: m.coalesced,
            })
            .collect();
        let HostProgress {
            steps: live_steps,
            todos: todos_by_turn,
        } = self.remote_handler.progress();
        let view = self.remote.view();
        let now_ms = now_unix_ms();
        let (pairing_uri, qr_expires_in_secs) = match view.active_pairing {
            Some(active) => {
                let remaining = active.expires_at_ms.saturating_sub(now_ms) / 1000;
                (Some(active.qr_uri), remaining)
            }
            None => (None, 0),
        };
        let lan_direct_enabled = self.lan_direct_active.load(Ordering::Relaxed);
        let pairing = HostPairingSnapshot {
            listener_enabled: view.enabled,
            bind_addr: view
                .port
                .map(|p| format!("127.0.0.1:{p}"))
                .unwrap_or_else(|| "127.0.0.1:0".to_owned()),
            pairing_uri,
            qr_expires_in_secs,
            host_port_count: u16::from(view.enabled) + u16::from(lan_direct_enabled),
            relay_enabled: self.relay_active.load(Ordering::Relaxed),
            relay_state: self.remote.relay_state(),
            lan_direct_enabled,
            discovered_routes: self.remote.lan_direct_routes(),
        };

        let mut paired_phones: Vec<HostPairedPhoneSnapshot> = view
            .phones
            .into_iter()
            .map(|p| HostPairedPhoneSnapshot {
                phone_id: p.phone_id,
                device_name: p.label,
                paired_at: format!("{}", p.paired_at_ms),
                last_seen: p
                    .last_seen_at_ms
                    .map(|ts| format!("Seen {ts}"))
                    .unwrap_or_else(|| "Paired".to_owned()),
                revoked: false,
            })
            .collect();
        for rec in self.remote.revocations().list() {
            if !paired_phones.iter().any(|p| p.phone_id == rec.phone_id) {
                paired_phones.push(HostPairedPhoneSnapshot {
                    phone_id: rec.phone_id,
                    device_name: "Revoked device".to_owned(),
                    paired_at: format!("{}", rec.revoked_at_ms),
                    last_seen: "Revoked".to_owned(),
                    revoked: true,
                });
            }
        }

        let agents = self.agents.list();
        let accounts = self.project_accounts(pairing.host_port_count, &agents);
        let account_login = self
            .active_login
            .lock()
            .ok()
            .map(|guard| guard.snapshot.clone())
            .unwrap_or_default();
        let providers = self.project_providers();
        let skills = self.project_skills();
        let plugins = self.project_plugins();
        let (mcp_servers, mcp_allowlist) = self.project_mcp();

        let mut board = self
            .seat
            .board
            .snapshot(ws.agents, &self.owner_id)
            .await
            .map_err(|e| StoreError::Backend(e.into()))?;
        board.thread_info = thread_info;
        board.automation = Coordinator {
            board: &self.seat.board,
            turns: &self.turns,
            owner: &self.owner_id,
            now: now_ms,
        }
        .automation(&board.agents)
        .await
        .map_err(|e| StoreError::Backend(e.into()))?;
        board.thread_bots = thread_bots;
        for entry in &board.inbox {
            use byok_bot_collaboration::rules::Subject;
            match &entry.subject {
                Subject::Question { question } => {
                    if let Some(q) = self
                        .turns
                        .bots()
                        .question(&self.config.tenant_id, question)
                        .await?
                    {
                        board.questions.push(q)
                    }
                }
                Subject::Card { card } => {
                    if let Some(c) = self.turns.bots().card(&self.config.tenant_id, card).await? {
                        board.cards.push(c)
                    }
                }
                _ => {}
            }
        }
        Ok(HostUiSnapshot {
            board,
            threads,
            messages,
            pending_approvals: ws.approvals,
            live_steps,
            todos_by_turn,
            pairing,
            paired_phones,
            accounts,
            supported_account_runtimes: self.supported_account_runtimes.clone(),
            account_login,
            providers,
            agents,
            looking_for_agents: self.seat.prefers_local_agent && !self.agents.has_looked(),
            skills,
            plugins,
            mcp_servers,
            mcp_allowlist,
        })
    }

    fn project_accounts(
        &self,
        host_port_count: u16,
        agents: &[LocalAgent],
    ) -> Vec<HostAccountSnapshot> {
        let mut out = vec![HostAccountSnapshot {
            id: "default".to_owned(),
            runtime: "personal-host".to_owned(),
            display_name: "Personal Host".to_owned(),
            active: true,
            paused: false,
            verification_required: false,
            look_again: false,
            is_default: true,
            host_state: format!("In-process · {host_port_count} remote listeners"),
            supports_login: false,
            supports_quota_probe: false,
            quota: QuotaState::default(),
        }];
        for rt in &self.supported_account_runtimes {
            let quota = self.account_quotas.state(rt, "default");
            let local = agents.iter().find(|agent| &agent.id == rt);
            let signed_out = local.is_some_and(|a| a.state == AgentState::SignedOut);
            // A look drops a check that contradicts it, also one that still runs. So where the two
            // differ here, the check came later.
            let (verification_required, look_again) = match &quota.last {
                Some(last) if last.needs_sign_in() => (true, false),
                Some(last) if matches!(last.sign_in, SignIn::In { .. }) => (false, signed_out),
                _ => (signed_out, false),
            };
            out.push(HostAccountSnapshot {
                id: "default".to_owned(),
                runtime: rt.clone(),
                display_name: format!("{rt} · {}", "System default"),
                active: !verification_required
                    && local.is_some_and(|a| a.state == AgentState::Ready),
                paused: false,
                verification_required,
                look_again,
                is_default: true,
                host_state: format!("{rt} · system default profile"),
                supports_login: true,
                supports_quota_probe: true,
                quota,
            });
        }
        for acct in self.accounts.list_managed(None) {
            let quota = self.account_quotas.state(&acct.brain, &acct.id);
            let verification_required =
                acct.verification_required || quota.last.as_ref().is_some_and(Quota::needs_sign_in);
            let identity = acct.identity.email.as_deref().unwrap_or("managed account");
            out.push(HostAccountSnapshot {
                id: acct.id,
                runtime: acct.brain.clone(),
                display_name: acct.label,
                active: !acct.paused && !verification_required,
                paused: acct.paused,
                verification_required,
                look_again: false,
                is_default: false,
                host_state: format!("{} · {identity}", acct.brain),
                supports_login: true,
                supports_quota_probe: true,
                quota,
            });
        }
        out
    }

    fn project_providers(&self) -> Vec<HostProviderSnapshot> {
        let rows = match self.providers.list() {
            Ok(rows) => rows,
            Err(err) => {
                log::error!("Failed to list providers: {err}");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for row in rows {
            match row {
                Ok(profile) => {
                    let protocol = protocol_slug(profile.provider.protocol);
                    let key_state = match profile.key {
                        KeyState::Stored => ProviderKeyState::Stored,
                        KeyState::Missing => ProviderKeyState::Missing,
                        KeyState::NotNeeded => ProviderKeyState::NotNeeded,
                    };
                    out.push(HostProviderSnapshot {
                        profile_hash: profile.binding.profile_hash.as_str().to_owned(),
                        name: profile.binding.profile_ref.as_str().to_owned(),
                        protocol: protocol.to_owned(),
                        base_url: profile.provider.base_url,
                        model: profile.provider.model,
                        output_tokens: profile.provider.output_tokens,
                        key_state,
                    });
                }
                Err(err) => {
                    log::error!("Skipping unreadable provider profile: {err}");
                }
            }
        }
        out
    }

    fn project_skills(&self) -> Vec<HostSkillSnapshot> {
        self.skills
            .list()
            .into_iter()
            .map(|skill| HostSkillSnapshot {
                id: skill.id.as_str().to_owned(),
                name: skill.name,
                description: skill.description,
                files: skill.files,
                digest: skill.digest,
            })
            .collect()
    }

    fn project_plugins(&self) -> Vec<HostPluginSnapshot> {
        let diagnostics_map = self.plugin_diagnostics.lock().ok();
        self.plugins
            .list()
            .into_iter()
            .map(|plugin| {
                let name = plugin.manifest.name;
                let diagnostics = diagnostics_map
                    .as_ref()
                    .and_then(|map| map.get(&name).cloned())
                    .unwrap_or_default();
                HostPluginSnapshot {
                    name,
                    version: plugin
                        .manifest
                        .version
                        .unwrap_or_else(|| "0.0.0".to_owned()),
                    skill_count: plugin.skills.len(),
                    mcp_count: plugin.mcp_servers.len(),
                    diagnostics,
                }
            })
            .collect()
    }

    fn project_mcp(&self) -> (Vec<HostMcpServerSnapshot>, Vec<HostMcpAllowlistSnapshot>) {
        let plugins = self.plugins.list();
        let owner = |server: &RemoteServerRecord| {
            let plugin = plugins
                .iter()
                .find(|p| p.mcp_servers.iter().any(|m| m.id.as_str() == server.id));
            match plugin {
                Some(p) => McpOwner::Plugin(p.manifest.name.clone().into()),
                None if crate::connectors::is_notion(server) => McpOwner::App,
                None => McpOwner::User,
            }
        };
        let servers = match self.remote_mcp.list_servers() {
            Ok(list) => list
                .into_iter()
                .map(|srv| {
                    let owner = owner(&srv);
                    let auth_summary = match srv.auth {
                        RemoteAuth::None => "none".to_owned(),
                        RemoteAuth::BearerToken => "bearer".to_owned(),
                        RemoteAuth::ApiKey { header } => format!("api-key:{header}"),
                        RemoteAuth::OAuth { .. } => "oauth".to_owned(),
                    };
                    HostMcpServerSnapshot {
                        owner,
                        id: srv.id,
                        name: srv.name,
                        url: srv.url,
                        auth_summary,
                        has_secret: srv.has_secret,
                    }
                })
                .collect(),
            Err(err) => {
                log::error!("Failed to list remote MCP servers: {err}");
                Vec::new()
            }
        };
        let allowlist = match self.remote_mcp.list_allowlist() {
            Ok(list) => list
                .into_iter()
                .map(|entry| HostMcpAllowlistSnapshot {
                    server_url: entry.server_url,
                    tool_name: entry.tool,
                })
                .collect(),
            Err(err) => {
                log::error!("Failed to list remote MCP allowlist: {err}");
                Vec::new()
            }
        };
        (servers, allowlist)
    }

    /// Attaches a `Watch` stream backed by P3a's bounded `AttemptId`-isolated `Live` snapshot.
    pub async fn watch_run(&self, run: &RunId) -> Result<Option<Watch>, StoreError> {
        self.app.watch(&self.config.tenant_id, run).await
    }
}

/// Another tool, plugin or part of Boki goes by the name.
pub(crate) const MCP_NAME_TAKEN: &str = "Another tool already has this name.";

fn mcp_problem(err: &RemoteError) -> McpProblem {
    match err {
        RemoteError::MissingSecret(_) | RemoteError::OAuth(_) => McpProblem::SignIn,
        // The SDK has no variant of its own for HTTP 401 and 403.
        RemoteError::Protocol(why) if why.contains("rejected authentication") => McpProblem::SignIn,
        RemoteError::Transport(_) => McpProblem::Unreachable,
        _ => McpProblem::Other,
    }
}

/// Why a tool was not added or changed, in the user's terms.
pub(crate) fn mcp_refusal(err: &BridgeError) -> String {
    match err {
        BridgeError::InvalidInput(why) if why == MCP_NAME_TAKEN => MCP_NAME_TAKEN,
        BridgeError::InvalidInput(_)
        | BridgeError::RemoteMcp(RemoteError::InvalidId | RemoteError::InvalidServerName(_)) => {
            "Use only letters, numbers, - and _ in the name."
        }
        BridgeError::RemoteMcp(RemoteError::InvalidUrl(_)) => {
            "Use an address that starts with https://."
        }
        BridgeError::RemoteMcp(RemoteError::InvalidSecret(_) | RemoteError::TooLong) => {
            "This token can’t be right. Copy it again."
        }
        err => {
            log::warn!("tool: {err}");
            "Boki couldn’t do that. Try again."
        }
    }
    .to_owned()
}

enum ResolvedRuntime {
    Worker(PathBuf),
    Candidates(Vec<Candidate>),
}

fn is_macos_bundle_exe_dir(dir: &Path) -> bool {
    dir.file_name() == Some(OsStr::new("MacOS"))
        && dir.parent().and_then(Path::file_name) == Some(OsStr::new("Contents"))
}

/// Resolves the `boki-worker` sidecar binary from explicit env override, sibling of `current_exe`,
/// macOS `Contents/Helpers`, or parent directory of `target/<profile>/deps/<test>`.
pub fn resolve_auto_worker_bin_from(
    current_exe: Option<&Path>,
    env_override: Option<&OsStr>,
) -> Option<PathBuf> {
    let exe_name = format!("{WORKER_BIN_NAME}{EXE_SUFFIX}");
    if let Some(raw) = env_override.filter(|v| !v.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(p.canonicalize().unwrap_or(p));
        }
        log::warn!("{WORKER_BIN_ENV} points to missing file: {}", p.display());
    }
    let current = current_exe?.canonicalize().ok()?;
    let sibling = current.with_file_name(&exe_name);
    if sibling.is_file() {
        return Some(sibling);
    }
    let exe_dir = current.parent()?;
    if is_macos_bundle_exe_dir(exe_dir) {
        let helper = exe_dir.parent()?.join("Helpers").join(&exe_name);
        if helper.is_file() {
            return Some(helper);
        }
    }
    let parent_bin = exe_dir.parent()?.join(&exe_name);
    if parent_bin.is_file() {
        return Some(parent_bin);
    }
    None
}

fn resolve_auto_worker_bin() -> Option<PathBuf> {
    let current = std::env::current_exe().ok();
    let env_override = std::env::var_os(WORKER_BIN_ENV);
    resolve_auto_worker_bin_from(current.as_deref(), env_override.as_deref())
}

struct ProbeDirGuard(PathBuf);

impl Drop for ProbeDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn create_probe_dir(parent: &Path) -> io::Result<ProbeDirGuard> {
    let base = if parent.is_dir() {
        parent.to_path_buf()
    } else {
        std::env::temp_dir()
    };
    let pid = std::process::id();
    for _ in 0..8 {
        let mut nonce = [0_u8; 8];
        getrandom::fill(&mut nonce).map_err(|e| io::Error::other(e.to_string()))?;
        let hex = u64::from_le_bytes(nonce);
        let dir = base.join(format!("boki-probe-{pid}-{hex:016x}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                let canonical = dir.canonicalize().unwrap_or(dir);
                return Ok(ProbeDirGuard(canonical));
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "failed to allocate unique worker probe directory",
    ))
}

/// Probes the configured `boki-worker` binary before [`PersonalHostBridge::open`] so
/// `byok_device::accounts::Accounts` registers all multi-account runtime descriptors from
/// `Descriptor::accounts` without runtime-name branching.
pub async fn discover_worker_descriptors(
    runtime_source: &RuntimeSource,
    scratch_parent: &Path,
) -> Result<Vec<Descriptor>, BridgeError> {
    let worker_bin = match runtime_source {
        RuntimeSource::Disabled | RuntimeSource::Candidates(_) => return Ok(Vec::new()),
        RuntimeSource::AutoWorker => match resolve_auto_worker_bin() {
            Some(bin) => bin,
            None => return Ok(Vec::new()),
        },
        RuntimeSource::WorkerBinary(path) => {
            if !path.is_file() {
                return Err(BridgeError::Bootstrap(format!(
                    "worker binary does not exist: {}",
                    path.display()
                )));
            }
            path.canonicalize().map_err(|e| {
                BridgeError::Bootstrap(format!(
                    "failed to canonicalize worker binary {}: {e}",
                    path.display()
                ))
            })?
        }
    };
    let probe_dir = create_probe_dir(scratch_parent)?;
    let workers = Workers::open(worker_bin, &probe_dir.0)
        .map_err(|e| BridgeError::Bootstrap(format!("worker probe setup failed: {e}")))?;
    let env = device_env::of_agents(std::env::vars_os());
    let runtimes = workers
        .brains(env)
        .await
        .map_err(|e| BridgeError::Bootstrap(format!("worker probe failed: {e}")))?;
    Ok(runtimes
        .into_iter()
        .map(|rt| rt.descriptor().clone())
        .collect())
}

fn format_account_status_summary(status: &AccountStatus) -> String {
    match status {
        AccountStatus::SignedIn {
            subscription,
            identity,
        } => {
            let tier = if *subscription {
                "Subscription active"
            } else {
                "Signed in"
            };
            match identity.as_ref().and_then(|id| id.email.as_deref()) {
                Some(email) if !email.is_empty() => format!("{tier} ({email})"),
                _ => tier.to_owned(),
            }
        }
        AccountStatus::SignedOut { reason } => match reason.as_deref().filter(|s| !s.is_empty()) {
            Some(reason) => format!("Signed out ({reason})"),
            None => "Signed out".to_owned(),
        },
        AccountStatus::Unknown { reason } => match reason.as_deref().filter(|s| !s.is_empty()) {
            Some(reason) => format!("Status unknown ({reason})"),
            None => "Status unknown".to_owned(),
        },
    }
}

/// What a draft says of its service. The model and the limit of an answer are the caller's to check.
fn drafted_provider(draft: &ProviderDraft) -> Result<Provider, BridgeError> {
    let base_url = draft.base_url.trim();
    if base_url.is_empty() {
        return Err(BridgeError::InvalidInput(
            "provider base URL is required".to_owned(),
        ));
    }
    Ok(Provider {
        protocol: parse_provider_protocol(&draft.protocol)?,
        vendor: draft.vendor.clone(),
        plan: draft.plan.clone(),
        base_url: base_url.to_owned(),
        model: draft.model.trim().to_owned(),
        context_tokens: 128_000,
        output_tokens: DEFAULT_OUTPUT_TOKENS,
        cache_retention: None,
        allow_lan_http: false,
        ca_cert_path: None,
        headers: BTreeMap::new(),
        temperature: None,
    })
}

fn project_preset(preset: byok_device::providers::ProviderPreset) -> ProviderPreset {
    use byok_device::providers::ProviderAccess as Access;
    ProviderPreset {
        vendor: preset.provider.into(),
        plan: preset.plan.map(Into::into),
        name: preset.name.into(),
        access: match preset.access {
            Access::Api => ProviderAccess::Api,
            Access::Gateway => ProviderAccess::Gateway,
            Access::Local => ProviderAccess::Local,
        },
        routes: preset
            .routes
            .into_iter()
            .map(|route| ProviderRoute {
                protocol: protocol_slug(route.protocol),
                base_url: route.base_url.into(),
            })
            .collect(),
    }
}

fn protocol_slug(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::OpenAiChat => "openai-chat",
        Protocol::OpenAiResponses => "openai-responses",
        Protocol::AnthropicMessages => "anthropic-messages",
        Protocol::GoogleGenerativeAi => "google-generative-ai",
    }
}

/// Parses a provider protocol slug into [`Protocol`], failing closed on unsupported values.
pub fn parse_provider_protocol(raw: &str) -> Result<Protocol, BridgeError> {
    match raw.trim() {
        "openai-chat" => Ok(Protocol::OpenAiChat),
        "openai-responses" => Ok(Protocol::OpenAiResponses),
        "anthropic-messages" => Ok(Protocol::AnthropicMessages),
        "google-generative-ai" => Ok(Protocol::GoogleGenerativeAi),
        other => Err(BridgeError::InvalidInput(format!(
            "unsupported provider protocol `{other}`"
        ))),
    }
}

/// Resolves a runtime companion binary (`<runtime_id>-runtime`) from explicit config, env override,
/// sibling of `worker_bin`, sibling of `current_exe`, or macOS `Contents/Helpers`.
pub fn resolve_runtime_bin_from(
    runtime_id: &str,
    configured: &BTreeMap<String, PathBuf>,
    worker_bin: &Path,
    current_exe: Option<&Path>,
    env_override: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(path) = configured.get(runtime_id) {
        return Some(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    }
    if let Some(raw) = env_override.filter(|v| !v.is_empty()) {
        let p = PathBuf::from(raw);
        return Some(p.canonicalize().unwrap_or(p));
    }
    let exe_name = format!("{runtime_id}-runtime{EXE_SUFFIX}");
    let beside_worker = worker_bin.with_file_name(&exe_name);
    if beside_worker.is_file() {
        return Some(beside_worker.canonicalize().unwrap_or(beside_worker));
    }
    let cur = current_exe?.canonicalize().ok()?;
    let beside_current = cur.with_file_name(&exe_name);
    if beside_current.is_file() {
        return Some(beside_current);
    }
    let exe_dir = cur.parent()?;
    if is_macos_bundle_exe_dir(exe_dir) {
        let helper = exe_dir.parent()?.join("Helpers").join(&exe_name);
        if helper.is_file() {
            return Some(helper);
        }
    }
    None
}

fn resolve_runtime_bin(
    runtime_id: &str,
    configured: &BTreeMap<String, PathBuf>,
    worker_bin: &Path,
) -> Option<PathBuf> {
    let env_key = format!(
        "BOKI_{}_RUNTIME_BIN",
        runtime_id.replace('-', "_").to_ascii_uppercase()
    );
    let env_override = std::env::var_os(env_key);
    let current = std::env::current_exe().ok();
    resolve_runtime_bin_from(
        runtime_id,
        configured,
        worker_bin,
        current.as_deref(),
        env_override.as_deref(),
    )
}

async fn run_live_watch(handler: Arc<HostRemoteHandler>, mut watch: Watch, turn_id: String) {
    let mut pending_todos: HashMap<String, AgentEvent> = HashMap::new();
    let mut last_unnamed_todo: HashMap<String, AgentEvent> = HashMap::new();
    loop {
        match watch.next().await {
            Ok(Some(Seen::Step(step))) => {
                if let Progress::Plain(plain) = &step.progress {
                    for ev in &plain.events {
                        let ReceivedEvent::Known(event) = ev else {
                            continue;
                        };
                        match event.as_ref() {
                            AgentEvent::Progress { text, .. } => {
                                handler.record_live_step(&turn_id, text.clone(), None);
                            }
                            AgentEvent::ToolUse {
                                tool,
                                tool_call_id,
                                input,
                                ..
                            } => {
                                if HARNESS_TODO_TOOLS.contains(&tool.as_str()) {
                                    if let Some(id) = tool_call_id.as_ref() {
                                        pending_todos
                                            .insert(id.as_str().to_owned(), (**event).clone());
                                    } else {
                                        last_unnamed_todo.insert(tool.clone(), (**event).clone());
                                    }
                                }
                                let detail = input.as_ref().map(|_| format!("tool={tool}"));
                                handler.record_live_step(&turn_id, format!("Using {tool}"), detail);
                            }
                            AgentEvent::ToolResult {
                                tool,
                                tool_call_id,
                                is_error,
                                ..
                            } => {
                                if HARNESS_TODO_TOOLS.contains(&tool.as_str()) {
                                    let matched_use = match tool_call_id.as_ref() {
                                        Some(id) => pending_todos.remove(id.as_str()),
                                        None => last_unnamed_todo.remove(tool.as_str()),
                                    };
                                    if is_readable_todo_result(event, matched_use.as_ref())
                                        && let Some(todos) =
                                            extract_todos(event, matched_use.as_ref())
                                    {
                                        handler.record_todos(&turn_id, todos);
                                    }
                                }
                                let summary = if *is_error == Some(true) {
                                    format!("Tool error: {tool}")
                                } else {
                                    format!("Finished {tool}")
                                };
                                handler.record_live_step(&turn_id, summary, None);
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(Some(Seen::Run(_))) => {
                handler.bump_and_notify();
            }
            Ok(Some(Seen::Missed(_))) => {}
            Ok(None) | Err(_) => break,
        }
    }
}

fn tool_value_to_json(value: &ToolValue) -> Option<Value> {
    serde_json::from_str(&value.json().to_text()).ok()
}

fn extract_todos(
    result: &AgentEvent,
    tool_use: Option<&AgentEvent>,
) -> Option<Vec<HostTodoSnapshot>> {
    let AgentEvent::ToolResult { tool, output, .. } = result else {
        return None;
    };
    match tool.as_str() {
        "TodoWrite" => {
            let Some(AgentEvent::ToolUse {
                input: Some(input), ..
            }) = tool_use
            else {
                return None;
            };
            let val = tool_value_to_json(input)?;
            let arr = val.get("todos")?.as_array()?;
            Some(parse_todo_items(arr, "content", false))
        }
        "update_plan" => {
            let Some(AgentEvent::ToolUse {
                input: Some(input), ..
            }) = tool_use
            else {
                return None;
            };
            let val = tool_value_to_json(input)?;
            let arr = val.get("plan")?.as_array()?;
            Some(parse_todo_items(arr, "step", false))
        }
        "todo" => {
            let val = tool_value_to_json(output.as_ref()?)?;
            let arr = val
                .get("result")?
                .get("details")?
                .get("tasks")?
                .as_array()?;
            Some(parse_todo_items(arr, "content", true))
        }
        _ => None,
    }
}

fn parse_todo_items(arr: &[Value], label_key: &str, skip_deleted: bool) -> Vec<HostTodoSnapshot> {
    let mut out = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        let status = item.get("status").and_then(Value::as_str).unwrap_or("");
        if skip_deleted && status == "deleted" {
            continue;
        }
        let label = item
            .get(label_key)
            .or_else(|| item.get("title"))
            .or_else(|| item.get("label"))
            .or_else(|| item.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("Task")
            .to_owned();
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("todo-{}", idx + 1));
        out.push(HostTodoSnapshot {
            id,
            label,
            done: status == "completed",
        });
    }
    out
}

/// Evaluates `byok_bot_collaboration::rules::decide_once` for a message send so two distinct
/// client `RequestKey`s inside the coalesce window return the SAME authoritative `Reply::Turn`.
#[allow(clippy::too_many_arguments)]
pub fn decide_send_once(
    bot: &Bot,
    thread: &BotThread,
    joinable: Option<&Turn>,
    candidate_turn: BotTurnId,
    request_key: &str,
    digest: &str,
    receipt: Option<&BotReceipt>,
    message_id: &str,
    text: &str,
    coalesce: Option<&Coalesce>,
    now_ms: u64,
) -> Result<(BotDecision, BotReply), byok_bot_collaboration::rules::Refusal> {
    let command = BotCommand::Send {
        bot,
        thread,
        joinable,
        new: candidate_turn,
        sender: "owner".into(),
        audience: byok_bot_collaboration::rules::Audience::DirectOwner,
        message: BotMessage {
            id: message_id.into(),
            text: text.into(),
            quoted: Vec::new(),
            images: Vec::new(),
            received_at: now_ms,
        },
        coalesce,
    };
    let decision = decide_once(
        BotRequest {
            key: request_key,
            digest,
            receipt,
        },
        command,
        now_ms,
    )?;
    let reply = match &decision {
        BotDecision::Commit { reply, .. } | BotDecision::Unchanged(reply) => reply.clone(),
    };
    Ok((decision, reply))
}

/// All of the Host that a start of a Code task needs, also by Boki itself.
#[cfg(target_os = "macos")]
pub(crate) struct CodeHost {
    remote: Arc<HostRemoteHandler>,
    seat: Arc<BokiSeat>,
    bot: BotId,
    workers: Arc<Mutex<Option<Workers>>>,
}

#[cfg(target_os = "macos")]
impl PersonalHostBridge {
    fn code_host(&self) -> CodeHost {
        CodeHost {
            remote: self.remote_handler.clone(),
            seat: self.seat.clone(),
            bot: self.bot_id.clone(),
            workers: self.workers.clone(),
        }
    }

    /// The model that works on tasks, for a question of its own. The profile and its key are read
    /// now, so a change of the user is for the next question.
    pub(crate) async fn code_model(
        &self,
        profile: Option<&crate::tasks::ReviewProfile>,
    ) -> Result<crate::managed::review::Model, TaskError> {
        let failed = |error: String| TaskError::Execution(error);
        let seat = self.code_host().code_seat(profile).await?;
        let target = HarnessTarget {
            harness_id: HarnessId::new(&seat.runtime).map_err(|e| failed(e.to_string()))?,
            selection: seat.selection,
            effort: None,
            service_tier: None,
            service_tier_fallback: None,
            account: None,
        };
        let target = Checked::new(target).map_err(|e| failed(e.to_string()))?;
        let candidates = self.account_candidates.lock();
        let candidates = candidates.map_err(|_| TaskError::Updating)?.clone();
        let folder = create_probe_dir(&self.device_dir).map_err(|e| failed(e.to_string()))?;
        let place = Place {
            home: folder.0.clone(),
            reads: None,
            scratch: folder.0.clone(),
            state: folder.0.clone(),
        };
        let launch = place.launch(device_env::of_agents(std::env::vars_os()));
        let chosen = Brains::new(candidates, self.providers.clone())
            .choose(&ExecutionTarget::Harness(target), launch, false)
            .await
            .map_err(|refusal| failed(refusal.reason))?;
        Ok(crate::managed::review::Model {
            runtime: chosen.brain,
            launch: chosen.launch,
            records: self.device_dir.join("review-processes"),
        })
    }
}

#[cfg(target_os = "macos")]
impl CodeHost {
    pub(crate) async fn require_code_worker(
        &self,
        only: Option<&crate::tasks::ReviewProfile>,
    ) -> Result<(), TaskError> {
        self.code_seat(only).await?;
        if let Some(profile) = only {
            // The bot can't open a thread with any other than this.
            let pinned = self.seat.board.task_model(&self.bot).await;
            let pinned = pinned.map_err(|e| TaskError::Execution(e.to_string()))?;
            if pinned
                .and_then(|row| row.value)
                .is_some_and(|it| it != profile.name)
            {
                return Err(TaskError::Refused(
                    "Boki’s tasks are set to another service. Choose that one for the queue, or change the setting.",
                ));
            }
        }
        Ok(())
    }

    /// None: the one that the user has chosen for the bot.
    async fn code_seat(
        &self,
        only: Option<&crate::tasks::ReviewProfile>,
    ) -> Result<Seat, TaskError> {
        if !self.remote.host_approves
            || self
                .workers
                .lock()
                .map_err(|_| TaskError::Updating)?
                .is_none()
        {
            return Err(TaskError::Refused(
                "Start the local Boki Worker with tool approvals first.",
            ));
        }
        let wanted = match only {
            Some(profile) => Some(profile.name.clone()),
            None => {
                self.seat
                    .board
                    .model_and_basis(&self.bot, false, None)
                    .await
                    .map_err(|e| TaskError::Execution(e.to_string()))?
                    .0
            }
        };
        let chosen = self
            .seat
            .seat(wanted.as_deref())?
            .map_err(TaskError::Execution)?;
        if let Some(profile) = only
            && !matches!(&chosen.selection, HarnessSelection::ByokProfile { provider_profile, .. }
                if provider_profile.profile_ref.as_str() == profile.name
                    && provider_profile.profile_hash.as_str() == profile.hash)
        {
            return Err(TaskError::Refused(crate::managed::OTHER_SERVICE));
        }
        if chosen.runtime != "pi" {
            return Err(TaskError::Refused(
                "Select a Pi model for Boki tasks in Settings.",
            ));
        }
        Ok(chosen)
    }

    pub(crate) async fn start_code_thread(
        &self,
        id: &str,
        task: &crate::tasks::Task,
        more: &str,
        only: Option<crate::tasks::ReviewProfile>,
    ) -> Result<(), TaskError> {
        let now = self.remote.app.environment.now();
        let call = BotCall::of_host(Intent::OpenThread {
            bot: self.bot.clone(),
            id: ThreadId::new(id).map_err(|e| TaskError::Execution(e.to_string()))?,
            routine: false,
            title: Title::new("Code task".to_string())
                .map_err(|e| TaskError::Execution(e.to_string()))?,
            provider: only.map(|service| service.name),
            availability: byok_bot_collaboration::rules::ProviderAvailability::Available,
        });
        self.remote
            .turns
            .command(&self.remote.tenant, &self.remote.owner_id, &call, now)
            .await
            .map_err(|e| TaskError::Execution(e.to_string()))?;
        let b = &task.brief;
        let prompt = format!(
            "Work only in this task's checkout. Do not commit, push or publish. Report checks and remaining issues.\n{}\n{}\n{}{more}",
            b.title,
            b.goal,
            b.criteria.join("\n")
        );
        self.remote
            .submit_owner_message_inner(id, id, None, &prompt, now, None)
            .await
            .map_err(|e| TaskError::Execution(e.to_string()))?;
        Ok(())
    }

    pub(crate) async fn stop_code_thread(&self, id: &str) -> Result<bool, TaskError> {
        match self.remote.cancel_turn_inner(id, None).await {
            Ok((_, result)) => Ok(result == "cancelled"),
            Err(BridgeError::Collaboration(BotStoreError::NotFound)) => Ok(false),
            Err(error) => Err(TaskError::Execution(error.to_string())),
        }
    }
}

#[cfg(test)]
mod profile_identity {
    use super::*;

    #[test]
    fn existing_profile_never_regenerates_or_switches_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("host")).unwrap();
        std::fs::File::create(root.join("host/byok.sqlite")).unwrap();
        let empty = MemorySecrets::default();
        assert!(desktop_identity(&empty, &root).is_err());
        assert!(empty.read(HOST_KEYS_SECRET_NAME).unwrap().is_none());
        let original = MemorySecrets::default();
        let expected = load_or_generate_host_keys(&original)
            .unwrap()
            .1
            .identity()
            .id();
        assert_eq!(
            desktop_identity(&original, &root)
                .unwrap()
                .1
                .identity()
                .id(),
            expected
        );
        let other = MemorySecrets::default();
        load_or_generate_host_keys(&other).unwrap();
        assert!(desktop_identity(&other, &root).is_err());
        assert_eq!(
            desktop_identity(&original, &root)
                .unwrap()
                .1
                .identity()
                .id(),
            expected
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn existing_keychain_reopens_in_fresh_process() {
        use byok_platform::key_store::KeyStore;
        use std::process::Command;
        if let Some(path) = std::env::var_os("BOKI_TEST_IDENTITY_DIRECTORY") {
            let root = PathBuf::from(path);
            let store = KeyStore::open_keychain(&root.join("test.keychain-db")).unwrap();
            if std::env::var_os("BOKI_TEST_RESIGNED").is_some() {
                match desktop_identity(&store, &root) {
                    Err(BridgeError::KeyStore(KeyStoreError::NeedsUser)) => {
                        println!("resigned keychain requires system approval")
                    }
                    Ok((_, keys)) => {
                        println!("Resigned actor opened the original identity.");
                        assert_eq!(
                            keys.identity().id().to_string(),
                            std::env::var("BOKI_TEST_EXPECTED_PUBLIC_ID").unwrap()
                        );
                    }
                    _ => panic!("Unexpected Keychain result"),
                }
                return;
            }
            let id = desktop_identity(&store, &root).unwrap().1.identity().id();
            assert_eq!(
                id.to_string(),
                std::env::var("BOKI_TEST_EXPECTED_PUBLIC_ID").unwrap()
            );
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("test.keychain-db");
        assert!(
            Command::new("/usr/bin/security")
                .env("HOME", &root)
                .args(["create-keychain", "-p", "test"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let store = KeyStore::open_keychain(&path).unwrap();
        let public = load_or_generate_host_keys(&store)
            .unwrap()
            .1
            .identity()
            .id();
        let alternate = root.join("BokiNext");
        std::fs::copy(std::env::current_exe().unwrap(), &alternate).unwrap();
        assert!(
            Command::new("/usr/bin/codesign")
                .args([
                    "--force",
                    "--sign",
                    "-",
                    "--identifier",
                    "com.aimpact.boki.test.next"
                ])
                .arg(&alternate)
                .status()
                .unwrap()
                .success()
        );
        for resigned in [false, true, false] {
            let mut actor = Command::new(if resigned {
                alternate.clone()
            } else {
                std::env::current_exe().unwrap()
            });
            if resigned {
                actor.env("BOKI_TEST_RESIGNED", "1");
            }
            let result = actor
                .env("HOME", &root)
                .env("BOKI_TEST_IDENTITY_DIRECTORY", &root)
                .env("BOKI_TEST_EXPECTED_PUBLIC_ID", public.to_string())
                .args([
                    "bridge::profile_identity::existing_keychain_reopens_in_fresh_process",
                    "--exact",
                    "--nocapture",
                ])
                .output()
                .unwrap();
            if resigned {
                println!("{}", String::from_utf8_lossy(&result.stdout));
            }
            assert!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
        }
    }
}
