//! Real backend bridge wiring `byok-rust` (P1 `Client::in_process`, P3a `Live` snapshot cache,
//! P3b `Runs::pending_approval` / `decide_approval`), `byok_bot_collaboration`
//! (`rules::decide_once` coalescing & `Receipt` idempotency), and `boki-remote` (`ADR-0079`
//! default-off loopback listener + `PhoneCommitCoordinator` revocation fence).

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use boki_remote::{
    ActivePairingView, DirectRoute, FilePhoneStore, HostKeyMaterial, HostKeys, LanDirectConfig,
    ListenerConfig, ListenerError, MobileRemoteService, P256PrivateKey, PairedPhoneStore, PhoneId,
    PhoneRemoteMethod, PhoneStoreError, RelayConfig, RelayConnectionState, RemoteBridgeHandler,
    RemoteEventSender, RemoteRpcError, RemoteRpcResult, RevocationRecord, RevocationStore,
    now_unix_ms,
};
use byok_bot_collaboration::rules::{
    Bot, Coalesce, Command as BotCommand, Decision as BotDecision, Message as BotMessage,
    Receipt as BotReceipt, Reply as BotReply, Request as BotRequest, Row as BotRow,
    Thread as BotThread, Title, Turn, decide as bot_decide, decide_once,
};
use byok_bot_collaboration::{BotId, ThreadId, TurnId as BotTurnId};
use byok_device::accounts::{AccountError, Accounts};
use byok_device::gateway::{
    RemoteAuth, RemoteError, RemoteMcpStore, RemoteSecret, RemoteSecretChange, RemoteSpec,
};
use byok_device::home::{DeviceRoot, HomeError};
use byok_device::http::{Client, IN_PROCESS_ORIGIN};
use byok_device::identity::{Identity, IdentityError, Secrets};
use byok_device::plugins::{PluginError, Plugins};
use byok_device::providers::{
    Capabilities, KeyChange, KeyState, Protocol, Provider, ProviderError, ProviderKey,
    ProviderProfileRef, Providers,
};
use byok_device::skills::{SkillError, Skills};
use byok_host::http::{
    AddressKey, App, Environment, Failure, Live, Login, Owner, Results, Settings, Usage, Watch,
};
use byok_host::runs::{ApprovalError, ApprovalVerdict, PendingApproval, Runs, Work};
use byok_kernel::run::{Home, Retry};
use byok_kernel::{AttemptId, Digest, InstallationId, RunId, TenantId};
use byok_platform::directory::{Directory, Kind};
use byok_platform::key_store::{KeyStoreError, MAX_SECRET_BYTES};
use byok_runtime::Descriptor;
use byok_store::blobs::Limits;
use byok_store::{Applied, FileBlobs, SqliteStore, StoreError};
use byok_wire::v9::common::SkillId;
use byok_wire::v9::{MessageType, Payload};
use http::request::Parts;
use http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::store::ProviderKeyState;

/// Secret slot storing the 64-byte Host keypair (`sign_32 || kem_32`) in `Secrets`.
pub const HOST_KEYS_SECRET_NAME: &str = "boki.remote.host-keys.v1";

const MAX_SECRET_NAME_BYTES: usize = 120;

/// Default blob storage limits for the Personal Host SQLite/file store.
pub const DEFAULT_BLOB_LIMITS: Limits = Limits {
    blob: 16 * 1024 * 1024,
    tenant: 64 * 1024 * 1024,
    uploads: 4,
};

const DEFAULT_BOT_ID: &str = "boki";
const DEFAULT_MAIN_THREAD_ID: &str = "thread-main";
const DEFAULT_MAIN_RUN_ID: &str = "run-main-101";
const DEFAULT_MAIN_TURN_ID: &str = "turn-101";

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

/// No-op `Results` sink storing metadata only while real artifact storage attaches externally.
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

fn write_private_atomic(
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
    if let Some(existing) = secrets.read(HOST_KEYS_SECRET_NAME)? {
        let raw = Zeroizing::new(existing);
        let (_material, sign_key, host_keys) =
            HostKeyMaterial::from_bytes(&raw).map_err(|e| BridgeError::HostKeys(e.to_string()))?;
        return Ok((sign_key, host_keys));
    }
    let (material, sign_key, host_keys) =
        HostKeyMaterial::generate().map_err(|e| BridgeError::HostKeys(e.to_string()))?;
    secrets.write(HOST_KEYS_SECRET_NAME, material.as_bytes())?;
    Ok((sign_key, host_keys))
}

/// Configuration for the in-process Desktop Personal Host bridge.
#[derive(Debug, Clone)]
pub struct PersonalHostConfig {
    pub storage_root: PathBuf,
    pub product_id: String,
    pub tenant_id: TenantId,
    pub live_snapshot_bytes: usize,
    pub account_descriptors: Vec<Descriptor>,
}

impl PersonalHostConfig {
    pub fn new(
        storage_root: impl Into<PathBuf>,
        product_id: impl Into<String>,
        tenant_id: TenantId,
    ) -> Self {
        Self {
            storage_root: storage_root.into(),
            product_id: product_id.into(),
            tenant_id,
            live_snapshot_bytes: Live::DEFAULT_SNAPSHOT_BYTES,
            account_descriptors: Vec::new(),
        }
    }

    pub fn with_account_descriptors(mut self, descriptors: Vec<Descriptor>) -> Self {
        self.account_descriptors = descriptors;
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
    pub thread_id: String,
    pub approval_id: String,
    pub attempt_id: String,
    pub turn_id: String,
    pub actor: String,
    pub target: String,
    pub impact: String,
    pub tool_name: Option<String>,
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

/// Plain account snapshot projected from `byok_device::accounts::Accounts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAccountSnapshot {
    pub id: String,
    pub runtime: String,
    pub display_name: String,
    pub active: bool,
    pub paused: bool,
    pub is_default: bool,
    pub host_state: String,
}

/// Plain model provider snapshot projected from `byok_device::providers::Providers` (no raw keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProviderSnapshot {
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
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
    pub threads: Vec<HostThreadSnapshot>,
    pub messages: Vec<HostMessageSnapshot>,
    pub pending_approvals: Vec<HostApprovalSnapshot>,
    pub live_steps: Vec<HostLiveStepSnapshot>,
    pub todos_by_turn: BTreeMap<String, Vec<HostTodoSnapshot>>,
    pub pairing: HostPairingSnapshot,
    pub paired_phones: Vec<HostPairedPhoneSnapshot>,
    pub accounts: Vec<HostAccountSnapshot>,
    pub providers: Vec<HostProviderSnapshot>,
    pub skills: Vec<HostSkillSnapshot>,
    pub plugins: Vec<HostPluginSnapshot>,
    pub mcp_servers: Vec<HostMcpServerSnapshot>,
    pub mcp_allowlist: Vec<HostMcpAllowlistSnapshot>,
}

#[derive(Clone, Debug)]
struct ApprovalDisplayMeta {
    actor: String,
    target: String,
    impact: String,
    tool_name: Option<String>,
    turn_id: String,
}

#[derive(Clone, Debug)]
struct WorkspaceThread {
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
    bot_thread: Option<BotThread>,
    joinable_turn: Option<Turn>,
    bound_run: Option<(RunId, AttemptId)>,
    approval_meta: Option<ApprovalDisplayMeta>,
}

#[derive(Clone, Debug)]
struct WorkspaceMessage {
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

#[derive(Default)]
struct HostWorkspace {
    seeded: bool,
    bot: Option<Bot>,
    threads: Vec<WorkspaceThread>,
    messages: Vec<WorkspaceMessage>,
    receipts: BTreeMap<String, BotReceipt>,
    live_steps: Vec<HostLiveStepSnapshot>,
    todos_by_turn: BTreeMap<String, Vec<HostTodoSnapshot>>,
    next_seq: u64,
    revision: u64,
}

impl HostWorkspace {
    fn alloc_id(&mut self, prefix: &str) -> String {
        self.next_seq = self.next_seq.saturating_add(1);
        format!("{prefix}-{}", self.next_seq)
    }

    fn bump_revision(&mut self) -> u64 {
        self.revision = self.revision.saturating_add(1);
        self.revision
    }
}

type ApprovalHook = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// `RemoteBridgeHandler` projecting validated `PHONE_REMOTE_METHODS` calls directly onto the
/// in-process `byok_host::http::App` and single-authority `HostWorkspace` under
/// `PhoneCommitCoordinator` fencing.
pub struct HostRemoteHandler {
    app: App,
    tenant: TenantId,
    active_run: Mutex<Option<RunId>>,
    approval_hook: Mutex<Option<ApprovalHook>>,
    workspace: Mutex<HostWorkspace>,
    changes_tx: watch::Sender<u64>,
    events: Mutex<Option<RemoteEventSender>>,
}

impl std::fmt::Debug for HostRemoteHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostRemoteHandler")
            .field("tenant", &self.tenant)
            .finish_non_exhaustive()
    }
}

impl HostRemoteHandler {
    pub fn new(app: App, tenant: TenantId) -> Self {
        let (changes_tx, _) = watch::channel(0u64);
        Self {
            app,
            tenant,
            active_run: Mutex::new(None),
            approval_hook: Mutex::new(None),
            workspace: Mutex::new(HostWorkspace::default()),
            changes_tx,
            events: Mutex::new(None),
        }
    }

    pub(crate) fn set_event_sender(&self, sender: RemoteEventSender) {
        if let Ok(mut guard) = self.events.lock() {
            *guard = Some(sender);
        }
    }

    /// Subscribes to monotonic workspace revisions emitted on every Host mutation.
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changes_tx.subscribe()
    }

    /// Sets the run projected into mobile `status` / `activity.cards` views when running without
    /// a seeded multi-thread workspace.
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

    fn notify_changed(&self, rev: u64) {
        let _ = self.changes_tx.send(rev);
        if let Ok(guard) = self.events.lock()
            && let Some(sender) = guard.as_ref()
        {
            sender.send(json!({ "kind": "changed", "seq": rev }));
        }
    }

    async fn collect_bound_approvals(&self) -> Result<Vec<HostApprovalSnapshot>, StoreError> {
        let bindings: Vec<(String, RunId, Option<ApprovalDisplayMeta>)> = self
            .workspace
            .lock()
            .ok()
            .map(|ws| {
                if ws.seeded {
                    ws.threads
                        .iter()
                        .filter_map(|t| {
                            t.bound_run.as_ref().map(|(run, _)| {
                                (t.id.clone(), run.clone(), t.approval_meta.clone())
                            })
                        })
                        .collect()
                } else {
                    Vec::new()
                }
            })
            .unwrap_or_default();

        if bindings.is_empty() {
            let Some(run) = self.current_run() else {
                return Ok(Vec::new());
            };
            let Some(item) = self.app.runs.pending_approval(&self.tenant, &run).await? else {
                return Ok(Vec::new());
            };
            return Ok(vec![HostApprovalSnapshot {
                thread_id: DEFAULT_MAIN_THREAD_ID.to_owned(),
                approval_id: item.approval_id.to_string(),
                attempt_id: item.attempt.as_str().to_owned(),
                turn_id: DEFAULT_MAIN_TURN_ID.to_owned(),
                actor: "Boki Main".to_owned(),
                target: "ToolGate approval".to_owned(),
                impact: "Single-shot ToolGate approval.".to_owned(),
                tool_name: None,
            }]);
        }

        let mut out = Vec::new();
        for (thread_id, run, meta) in bindings {
            if let Some(item) = self.app.runs.pending_approval(&self.tenant, &run).await? {
                let (actor, target, impact, tool_name, turn_id) = match meta {
                    Some(m) => (m.actor, m.target, m.impact, m.tool_name, m.turn_id),
                    None => (
                        "Boki Main".to_owned(),
                        "ToolGate approval".to_owned(),
                        "Single-shot ToolGate approval.".to_owned(),
                        None,
                        DEFAULT_MAIN_TURN_ID.to_owned(),
                    ),
                };
                out.push(HostApprovalSnapshot {
                    thread_id,
                    approval_id: item.approval_id.to_string(),
                    attempt_id: item.attempt.as_str().to_owned(),
                    turn_id,
                    actor,
                    target,
                    impact,
                    tool_name,
                });
            }
        }
        Ok(out)
    }

    fn build_activity_card_json(item: &HostApprovalSnapshot) -> Value {
        let summary_text = format!("{} · {}", item.actor, item.target);
        let active_tool = item.tool_name.as_deref().unwrap_or("tool_gate").to_owned();
        json!({
            "taskId": item.attempt_id,
            "botId": DEFAULT_BOT_ID,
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
        approvals: &[HostApprovalSnapshot],
        requested_thread: Option<&str>,
    ) -> Value {
        let approval_by_thread: HashMap<&str, &HostApprovalSnapshot> = approvals
            .iter()
            .map(|a| (a.thread_id.as_str(), a))
            .collect();

        let (threads, messages) = self
            .workspace
            .lock()
            .ok()
            .map(|ws| (ws.threads.clone(), ws.messages.clone()))
            .unwrap_or_default();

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

        for t in &threads {
            let pending = approval_by_thread.get(t.id.as_str()).copied();
            let projected_status: &'static str = if pending.is_some() {
                "needs_you"
            } else {
                match t.status_slug.as_str() {
                    "needs_you" => "needs_you",
                    "working" => "working",
                    "ready_for_review" => "ready_for_review",
                    "waiting" => "waiting",
                    "resolved" => "resolved",
                    _ => "idle",
                }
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
                "botId": DEFAULT_BOT_ID,
                "origin": if t.is_main { "main" } else { "owner" },
                "title": t.title,
                "state": "open",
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
            if let Some(turn) = t.active_turn_id.as_ref()
                && matches!(projected_status, "working" | "needs_you")
            {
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

        let bot_state = if busy { "working" } else { "idle" };
        let main_thread_id = threads
            .iter()
            .find(|t| t.is_main)
            .map(|t| t.id.as_str())
            .unwrap_or(DEFAULT_MAIN_THREAD_ID);

        let selected_id = requested_thread
            .filter(|id| thread_summaries.iter().any(|(tid, _)| tid == id))
            .map(str::to_owned)
            .or_else(|| thread_summaries.first().map(|(tid, _)| tid.clone()));

        let mut board = json!({
            "bots": [{
                "id": DEFAULT_BOT_ID,
                "name": "Boki",
                "role": "assistant",
                "persona": "Personal agent",
                "model": "device-default",
                "archived": false,
                "state": bot_state,
                "pendingApprovals": approvals.len(),
                "mainThreadId": main_thread_id,
            }],
            "roles": [{ "id": "assistant" }],
            "models": [{
                "id": "device-default",
                "label": "Personal Host",
                "runtime": "pi",
                "mcpToolsets": true,
                "skills": true,
                "resources": true,
                "keyProfile": false,
            }],
            "providerLabels": [],
            "groups": groups,
            "needsYou": needs_you_count,
            "busy": busy,
            "deviceName": "Boki Desktop",
        });

        if let Some(tid) = selected_id
            && let Some((_, summary)) = thread_summaries.into_iter().find(|(id, _)| id == &tid)
        {
            let items: Vec<Value> = messages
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
                        "botId": DEFAULT_BOT_ID,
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

    fn apply_approval_outcome_to_workspace(
        &self,
        attempt: &AttemptId,
        approval_id: &str,
        approve: bool,
        choice_label: &str,
        thread_hint: Option<&str>,
    ) {
        let rev = {
            let Ok(mut ws) = self.workspace.lock() else {
                return;
            };
            if !ws.seeded {
                return;
            }
            let Some(idx) = ws.threads.iter().position(|t| {
                thread_hint.is_some_and(|hint| t.id == hint)
                    || t.bound_run
                        .as_ref()
                        .is_some_and(|(_, bound_attempt)| bound_attempt == attempt)
            }) else {
                return;
            };
            let thread_id = ws.threads[idx].id.clone();
            let turn_id = ws.threads[idx].active_turn_id.clone();
            let (actor, target) = match ws.threads[idx].approval_meta.as_ref() {
                Some(m) => (m.actor.clone(), m.target.clone()),
                None => ("Boki Main".to_owned(), approval_id.to_owned()),
            };
            ws.threads[idx].status_slug = if approve {
                "working".to_owned()
            } else {
                "idle".to_owned()
            };
            ws.threads[idx].needs_you_reason = None;
            ws.threads[idx].subtitle = if approve {
                "Executing approved step".to_owned()
            } else {
                "Rejected by owner".to_owned()
            };
            let msg_key = ws.alloc_id("msg");
            ws.messages.push(WorkspaceMessage {
                key: msg_key,
                thread_id,
                request_key: None,
                turn_id: turn_id.clone(),
                author_kind: "system".to_owned(),
                text: format!("{actor} · {target} -> {choice_label}"),
                delivery_note: None,
                at_ms: now_unix_ms(),
                coalesced: false,
            });
            if let Some(tid) = turn_id {
                let seq = ws.live_steps.len() as u64 + 1;
                ws.live_steps.push(HostLiveStepSnapshot {
                    seq,
                    turn_id: tid,
                    summary: if approve {
                        "Approval granted".to_owned()
                    } else {
                        "Approval rejected".to_owned()
                    },
                    detail: Some(format!("{target} -> {choice_label}")),
                });
            }
            ws.bump_revision()
        };
        self.notify_changed(rev);
    }

    fn submit_owner_message_inner(
        &self,
        thread_id: &str,
        request_key: &str,
        message_key: Option<&str>,
        text: &str,
        now_ms: u64,
    ) -> Result<String, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("empty message".to_owned());
        }
        let digest = format!("len:{}:{trimmed}", trimmed.len());
        let (turn_id, rev) = {
            let mut ws = self
                .workspace
                .lock()
                .map_err(|_| "workspace lock poisoned".to_owned())?;
            if let Some(receipt) = ws.receipts.get(request_key).cloned()
                && let Some(existing_turn) = receipt.turn()
                && receipt.answer.as_ref().is_some_and(|a| a.digest == digest)
            {
                return Ok(existing_turn.as_str().to_owned());
            }

            let Some(bot) = ws.bot.clone() else {
                // Unseeded standalone handler fallback (used by narrow protocol tests).
                let turn = format!("turn-{}", now_ms);
                return Ok(turn);
            };
            let Some(thread_idx) = ws.threads.iter().position(|t| t.id == thread_id) else {
                return Err("unknown thread".to_owned());
            };
            let Some(bot_thread) = ws.threads[thread_idx].bot_thread.clone() else {
                return Err("thread unavailable".to_owned());
            };
            let joinable = ws.threads[thread_idx].joinable_turn.clone();
            let candidate_id = ws.alloc_id("turn");
            let candidate_turn =
                BotTurnId::new(&candidate_id).map_err(|e| format!("invalid turn id: {e}"))?;
            let msg_id = message_key
                .map(str::to_owned)
                .unwrap_or_else(|| ws.alloc_id("msg"));
            let coalesce = Coalesce::new(10_000, 8, 1024, 32_768).ok();
            let prev_receipt = ws.receipts.get(request_key);
            let (decision, reply) = decide_send_once(
                &bot,
                &bot_thread,
                joinable.as_ref(),
                candidate_turn,
                request_key,
                &digest,
                prev_receipt,
                &msg_id,
                trimmed,
                coalesce.as_ref(),
                now_ms,
            )
            .map_err(|e| e.to_string())?;

            let BotReply::Turn(settled_turn) = reply else {
                return Err("unexpected bot reply".to_owned());
            };
            let mut already_coalesced = false;
            if let BotDecision::Commit { rows, .. } = decision {
                for row in rows {
                    match row {
                        BotRow::Thread(t) => ws.threads[thread_idx].bot_thread = Some(t),
                        BotRow::Turn(turn) => {
                            already_coalesced = ws.threads[thread_idx]
                                .joinable_turn
                                .as_ref()
                                .is_some_and(|prev| prev.id == turn.id);
                            ws.threads[thread_idx].joinable_turn = Some(turn);
                        }
                        BotRow::Receipt(r) => {
                            ws.receipts.insert(r.key.clone(), r);
                        }
                        _ => {}
                    }
                }
            }
            let turn_str = settled_turn.as_str().to_owned();
            ws.threads[thread_idx].active_turn_id = Some(turn_str.clone());
            if ws.threads[thread_idx].status_slug == "idle" {
                ws.threads[thread_idx].status_slug = "working".to_owned();
            }
            let delivery_note = if already_coalesced {
                format!("Coalesced into {turn_str}")
            } else {
                format!("Turn {turn_str}")
            };
            let existing_msg_idx = ws.messages.iter().position(|m| m.key == msg_id);
            if existing_msg_idx.is_none() {
                ws.messages.push(WorkspaceMessage {
                    key: msg_id,
                    thread_id: thread_id.to_owned(),
                    request_key: Some(request_key.to_owned()),
                    turn_id: Some(turn_str.clone()),
                    author_kind: "owner".to_owned(),
                    text: trimmed.to_owned(),
                    delivery_note: Some(delivery_note),
                    at_ms: now_ms,
                    coalesced: already_coalesced,
                });
            }
            (turn_str, ws.bump_revision())
        };
        self.notify_changed(rev);
        Ok(turn_id)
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
            match method {
                PhoneRemoteMethod::Status => {
                    let approvals = self
                        .collect_bound_approvals()
                        .await
                        .map_err(|_| RemoteRpcError::new("store_unavailable"))?;
                    let active_work = self
                        .workspace
                        .lock()
                        .ok()
                        .map(|ws| {
                            if ws.seeded {
                                ws.threads
                                    .iter()
                                    .filter(|t| {
                                        matches!(t.status_slug.as_str(), "working" | "needs_you")
                                    })
                                    .count()
                                    .max(approvals.len())
                            } else {
                                approvals.len()
                            }
                        })
                        .unwrap_or(approvals.len());
                    Ok(json!({
                        "state": "running",
                        "pid": std::process::id(),
                        "activeWork": active_work,
                    }))
                }
                PhoneRemoteMethod::BoardView => {
                    let approvals = self
                        .collect_bound_approvals()
                        .await
                        .map_err(|_| RemoteRpcError::new("store_unavailable"))?;
                    let requested_thread = params.get("threadId").and_then(Value::as_str);
                    Ok(self.build_board_view_json(&approvals, requested_thread))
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
                        .or_else(|| approvals.first())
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
                    let label = if approve { "Approve once" } else { "Reject" };
                    self.apply_approval_outcome_to_workspace(
                        &attempt,
                        approval_id,
                        approve,
                        label,
                        None,
                    );
                    // `phone_sanitize` enforces void (`null`) replies for `activity.approve`/`reject`.
                    Ok(Value::Null)
                }
                PhoneRemoteMethod::ThreadOpen => {
                    let thread_id = params
                        .get("threadId")
                        .and_then(Value::as_str)
                        .unwrap_or(DEFAULT_MAIN_THREAD_ID);
                    Ok(json!({ "threadId": thread_id }))
                }
                PhoneRemoteMethod::ThreadSend => {
                    let thread_id = params
                        .get("threadId")
                        .and_then(Value::as_str)
                        .unwrap_or(DEFAULT_MAIN_THREAD_ID);
                    let text = params
                        .get("text")
                        .or_else(|| params.get("message"))
                        .and_then(Value::as_str)
                        .ok_or(RemoteRpcError::new("invalid_params"))?;
                    let req_key = params
                        .get("requestKey")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("phone-{}", now_unix_ms()));
                    let msg_key = params.get("messageKey").and_then(Value::as_str);
                    let turn_id = self
                        .submit_owner_message_inner(
                            thread_id,
                            &req_key,
                            msg_key,
                            text,
                            now_unix_ms(),
                        )
                        .map_err(|_| RemoteRpcError::new("invalid_params"))?;
                    Ok(json!({ "turnId": turn_id }))
                }
                PhoneRemoteMethod::ThreadCancel => {
                    let turn_id = params
                        .get("turnId")
                        .and_then(Value::as_str)
                        .unwrap_or(DEFAULT_MAIN_TURN_ID);
                    Ok(json!({ "turnId": turn_id, "result": "already_settled" }))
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
                    if let Some(tid) = params.get("threadId").and_then(Value::as_str)
                        && let Ok(mut ws) = self.workspace.lock()
                        && let Some(thread) = ws.threads.iter_mut().find(|t| t.id == tid)
                    {
                        thread.unread = false;
                        let rev = ws.bump_revision();
                        drop(ws);
                        self.notify_changed(rev);
                    }
                    Ok(Value::Null)
                }
                PhoneRemoteMethod::ThreadDecideCard | PhoneRemoteMethod::ThreadAct => {
                    Ok(Value::Null)
                }
            }
        })
    }
}

/// Complete in-process Desktop Personal Host paired with default-off `MobileRemoteService`.
pub struct PersonalHostBridge {
    config: PersonalHostConfig,
    app: App,
    client: Client,
    identity: Arc<Identity>,
    accounts: Accounts,
    providers: Providers,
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

        let store = Arc::new(SqliteStore::open(&host_dir.join("byok.sqlite"))?);
        let blobs = Arc::new(FileBlobs::open(
            &host_dir.join("blobs"),
            DEFAULT_BLOB_LIMITS,
        )?);
        let settings = Settings {
            live_snapshot_bytes: config.live_snapshot_bytes,
            ..Settings::default()
        };
        let app = App {
            runs: Runs::alone(store, blobs),
            results: Arc::new(InMemoryResults::default()),
            address_key: AddressKey::new(address_secret),
            live: Live::with_snapshot_bytes(config.live_snapshot_bytes),
            usage: Usage::default(),
            login: Arc::new(LocalDenyLogin),
            environment: Arc::new(HostClock),
            settings,
        };

        let app_for_client = app.clone();
        let client = Client::in_process(move |req| {
            let app = app_for_client.clone();
            async move { app.handle(req).await }
        });
        let shared_secrets = SharedSecrets::new(Arc::from(secrets));
        let device_root = DeviceRoot::open(&device_dir)?;
        Directory::open(&device_dir)?.create_dir_all(Path::new("skills"))?;
        let identity = Arc::new(Identity::open_with_client(
            &device_root,
            config.product_id.clone(),
            client.clone(),
            Box::new(shared_secrets.clone()),
        )?);
        let accounts = Accounts::open(&device_root, &config.account_descriptors)?;
        let providers = Providers::open(&device_root, Box::new(shared_secrets.clone()))?;
        let pinned_skills = PinnedSkillsStore::open(&device_dir)?;
        let skills = Skills::from_root(&device_dir.join("skills"))?;
        for (id, path) in pinned_skills.entries()? {
            let skill_id = SkillId::new(id.as_str()).map_err(|e| {
                BridgeError::InvalidInput(format!("invalid pinned skill id `{id}`: {e}"))
            })?;
            skills.pin(skill_id, &path)?;
        }
        let remote_mcp = RemoteMcpStore::open(&device_root, Box::new(shared_secrets))?;
        let plugins = Plugins::open(&device_root, skills.clone(), remote_mcp.clone())?;

        let revocations =
            RevocationStore::open(&config.storage_root).map_err(ListenerError::from)?;
        let phones = Arc::new(FilePhoneStore::open(&config.storage_root, &revocations)?);
        let remote_handler = Arc::new(HostRemoteHandler::new(
            app.clone(),
            config.tenant_id.clone(),
        ));
        let listener_config = ListenerConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: None,
            ..ListenerConfig::default()
        };
        let remote = MobileRemoteService::new(
            &config.storage_root,
            Arc::clone(&host_keys),
            phones.clone(),
            remote_handler.clone(),
            listener_config,
        )?;
        remote_handler.set_event_sender(remote.event_sender());

        Ok(Self {
            config,
            app,
            client,
            identity,
            accounts,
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
            relay_active: AtomicBool::new(false),
            lan_direct_active: AtomicBool::new(false),
        })
    }

    /// Seeds the default Personal Host workspace backed by real SQLite `Runs::submit`,
    /// `task.progress`, `task.await_approval`, and `byok_bot_collaboration` state.
    pub async fn bootstrap_default_workspace(&self) -> Result<(), BridgeError> {
        {
            let ws = self
                .remote_handler
                .workspace
                .lock()
                .map_err(|_| BridgeError::Bootstrap("workspace lock poisoned".to_owned()))?;
            if ws.seeded {
                return Ok(());
            }
        }

        let issued = self
            .app
            .issue_pairing_code(Owner {
                tenant: self.config.tenant_id.clone(),
                product: self.config.product_id.clone(),
            })
            .await
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        let installation = self.identity.pair(&issued.code).await?;
        let token = self
            .identity
            .access_token()
            .await
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?
            .expose()
            .to_owned();
        let device_id = installation.device_id.as_str().to_owned();

        let run =
            RunId::new(DEFAULT_MAIN_RUN_ID).map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        let attempt = AttemptId::new(format!("{DEFAULT_MAIN_RUN_ID}.1"))
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;

        let offer_json = json!({
            "instruction": "Schedule tomorrow's standup review at 09:00.",
            "agentRef": { "agentId": "boki-main", "profileRevision": "1" },
            "session": { "mode": "fresh" },
            "target": { "lane": "harness", "harnessId": "pi", "selection": { "mode": "device-default" } },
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
        let Payload::TaskOffer(offer) =
            Payload::decode(MessageType::TaskOffer, &offer_json.to_string())
                .map_err(|e| BridgeError::Bootstrap(e.to_string()))?
        else {
            return Err(BridgeError::Bootstrap("expected TaskOffer".to_owned()));
        };
        let now_ms = self.app.environment.now();
        let applied = self
            .app
            .runs
            .submit(
                &self.config.tenant_id,
                Work {
                    run: run.clone(),
                    installation: InstallationId::new(&device_id)
                        .map_err(|e| BridgeError::Bootstrap(e.to_string()))?,
                    offer: *offer,
                    home: Home::Writer,
                    wait: 60_000,
                    retry: Retry::default(),
                },
                now_ms,
            )
            .await
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        if applied != Applied::Committed {
            return Err(BridgeError::Bootstrap(format!(
                "run submit returned {applied:?}"
            )));
        }

        let messages = vec![
            host_env_msg(
                1,
                "task.claim",
                attempt.as_str(),
                json!({
                    "deviceId": device_id,
                    "agentRef": { "agentId": "boki-main", "profileRevision": "1" },
                    "executor": { "id": "pi" },
                }),
            ),
            host_env_msg(2, "task.started", attempt.as_str(), json!({})),
            host_env_msg(
                3,
                "task.progress",
                attempt.as_str(),
                json!({ "seq": 1, "events": [{ "type": "progress", "text": "Paused at ToolGate" }] }),
            ),
            host_env_msg(
                4,
                "task.await_approval",
                attempt.as_str(),
                json!({
                    "approvalId": "appr-1",
                    "summary": "Gateway MCP · calendar.create_event",
                }),
            ),
        ];
        let body = json!({ "messages": messages }).to_string();
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("{IN_PROCESS_ORIGIN}/byok/messages"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(http_body_util::Full::new(bytes::Bytes::from(body)))
            .map_err(|e| BridgeError::Bootstrap(e.to_string()))?;
        let resp = self.app.handle(req).await;
        if resp.status() != StatusCode::OK {
            return Err(BridgeError::Bootstrap(format!(
                "seed messages failed with HTTP {}",
                resp.status()
            )));
        }

        let create = BotCommand::CreateBot {
            bot: BotId::new(DEFAULT_BOT_ID).map_err(|e| BridgeError::Bootstrap(e.to_string()))?,
            main: ThreadId::new(DEFAULT_MAIN_THREAD_ID)
                .map_err(|e| BridgeError::Bootstrap(e.to_string()))?,
            title: Title::new("Boki").map_err(|e| BridgeError::Bootstrap(e.to_string()))?,
        };
        let BotDecision::Commit { rows, .. } =
            bot_decide(create, now_ms).map_err(|e| BridgeError::Bootstrap(e.to_string()))?
        else {
            return Err(BridgeError::Bootstrap("expected bot commit".to_owned()));
        };
        let (BotRow::Bot(bot), BotRow::Thread(main_bot_thread)) = (&rows[0], &rows[1]) else {
            return Err(BridgeError::Bootstrap("unexpected bot rows".to_owned()));
        };

        let rev;
        {
            let mut ws = self
                .remote_handler
                .workspace
                .lock()
                .map_err(|_| BridgeError::Bootstrap("workspace lock poisoned".to_owned()))?;
            ws.seeded = true;
            ws.bot = Some(bot.clone());
            ws.threads = vec![
                WorkspaceThread {
                    id: DEFAULT_MAIN_THREAD_ID.to_owned(),
                    title: "Main".to_owned(),
                    subtitle: "Tool approval required".to_owned(),
                    is_main: true,
                    status_slug: "needs_you".to_owned(),
                    needs_you_reason: Some("tool_approval".to_owned()),
                    review_seq: 0,
                    unread: false,
                    active_turn_id: Some(DEFAULT_MAIN_TURN_ID.to_owned()),
                    runtime_label: "pi".to_owned(),
                    tool_gate_supported: true,
                    at_ms: now_ms,
                    bot_thread: Some(main_bot_thread.clone()),
                    joinable_turn: None,
                    bound_run: Some((run.clone(), attempt.clone())),
                    approval_meta: Some(ApprovalDisplayMeta {
                        actor: "Boki Main".to_owned(),
                        target: "Gateway MCP · calendar.create_event".to_owned(),
                        impact: "Creates one calendar event for tomorrow at 09:00.".to_owned(),
                        tool_name: Some("calendar.create_event".to_owned()),
                        turn_id: DEFAULT_MAIN_TURN_ID.to_owned(),
                    }),
                },
                WorkspaceThread {
                    id: "thread-review-1".to_owned(),
                    title: "Release notes draft".to_owned(),
                    subtitle: "Draft ready to inspect".to_owned(),
                    is_main: false,
                    status_slug: "ready_for_review".to_owned(),
                    needs_you_reason: None,
                    review_seq: 3,
                    unread: true,
                    active_turn_id: None,
                    runtime_label: "pi".to_owned(),
                    tool_gate_supported: true,
                    at_ms: now_ms,
                    bot_thread: None,
                    joinable_turn: None,
                    bound_run: None,
                    approval_meta: None,
                },
                WorkspaceThread {
                    id: "thread-wait-1".to_owned(),
                    title: "CI monitor".to_owned(),
                    subtitle: "Queued behind delegated task".to_owned(),
                    is_main: false,
                    status_slug: "waiting".to_owned(),
                    needs_you_reason: None,
                    review_seq: 0,
                    unread: false,
                    active_turn_id: None,
                    runtime_label: "codex".to_owned(),
                    tool_gate_supported: false,
                    at_ms: now_ms,
                    bot_thread: None,
                    joinable_turn: None,
                    bound_run: None,
                    approval_meta: None,
                },
            ];
            ws.messages = vec![
                WorkspaceMessage {
                    key: "msg-seed-1".to_owned(),
                    thread_id: DEFAULT_MAIN_THREAD_ID.to_owned(),
                    request_key: Some("req-seed-1".to_owned()),
                    turn_id: Some(DEFAULT_MAIN_TURN_ID.to_owned()),
                    author_kind: "owner".to_owned(),
                    text: "Schedule tomorrow's standup review at 09:00.".to_owned(),
                    delivery_note: None,
                    at_ms: now_ms,
                    coalesced: false,
                },
                WorkspaceMessage {
                    key: "msg-seed-2".to_owned(),
                    thread_id: DEFAULT_MAIN_THREAD_ID.to_owned(),
                    request_key: None,
                    turn_id: Some(DEFAULT_MAIN_TURN_ID.to_owned()),
                    author_kind: "assistant".to_owned(),
                    text: "I prepared the calendar request and paused at ToolGate for your decision."
                        .to_owned(),
                    delivery_note: None,
                    at_ms: now_ms,
                    coalesced: false,
                },
                WorkspaceMessage {
                    key: "msg-review-1".to_owned(),
                    thread_id: "thread-review-1".to_owned(),
                    request_key: None,
                    turn_id: None,
                    author_kind: "assistant".to_owned(),
                    text: "Drafted release notes summary. Review when ready; nothing is auto-accepted."
                        .to_owned(),
                    delivery_note: None,
                    at_ms: now_ms,
                    coalesced: false,
                },
            ];
            ws.live_steps = vec![HostLiveStepSnapshot {
                seq: 1,
                turn_id: DEFAULT_MAIN_TURN_ID.to_owned(),
                summary: "Paused at ToolGate".to_owned(),
                detail: Some("Waiting for explicit single-shot decision.".to_owned()),
            }];
            ws.todos_by_turn.insert(
                DEFAULT_MAIN_TURN_ID.to_owned(),
                vec![
                    HostTodoSnapshot {
                        id: "todo-1".to_owned(),
                        label: "Inspect workspace status".to_owned(),
                        done: true,
                    },
                    HostTodoSnapshot {
                        id: "todo-2".to_owned(),
                        label: "Await ToolGate approval".to_owned(),
                        done: false,
                    },
                ],
            );
            rev = ws.bump_revision();
        }
        self.remote_handler.set_active_run(Some(run));
        self.remote_handler.notify_changed(rev);
        Ok(())
    }

    /// Fixed virtual origin used by the in-process transport (`https://byok.internal`).
    pub fn identity_origin(&self) -> &str {
        IN_PROCESS_ORIGIN
    }

    pub fn app(&self) -> &App {
        &self.app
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

    /// Deletes a device-managed account and its isolated directory.
    pub fn delete_account(&self, runtime: &str, id: &str) -> Result<(), BridgeError> {
        self.accounts.delete(runtime, id)?;
        Ok(())
    }

    /// Creates or updates a provider profile in `DeviceRoot` + shared `Secrets`.
    /// Raw API keys are wrapped in `ProviderKey` and never returned or logged.
    pub fn save_provider(
        &self,
        name: &str,
        base_url: &str,
        model: &str,
        api_key: &str,
    ) -> Result<(), BridgeError> {
        let name = name.trim();
        let base_url = base_url.trim();
        let model = model.trim();
        let api_key = api_key.trim();
        let profile_ref = ProviderProfileRef::new(name).map_err(|e| {
            BridgeError::InvalidInput(format!("invalid provider ref `{name}`: {e}"))
        })?;
        if base_url.is_empty() {
            return Err(BridgeError::InvalidInput(
                "provider base URL is required".to_owned(),
            ));
        }
        if model.is_empty() {
            return Err(BridgeError::InvalidInput(
                "provider model is required".to_owned(),
            ));
        }
        let protocol = Protocol::OpenAiChat;
        let key_change = if !api_key.is_empty() {
            KeyChange::Set(ProviderKey::new(api_key.to_owned()))
        } else {
            let can_keep = self.providers.list().ok().is_some_and(|rows| {
                rows.into_iter().flatten().any(|p| {
                    p.binding.profile_ref == profile_ref
                        && p.provider.base_url == base_url
                        && p.provider.protocol == protocol
                })
            });
            if can_keep {
                KeyChange::Keep
            } else {
                KeyChange::Missing
            }
        };
        let provider = Provider {
            protocol,
            vendor: None,
            plan: None,
            base_url: base_url.to_owned(),
            model: model.to_owned(),
            context_tokens: 128_000,
            output_tokens: 8_192,
            cache_retention: None,
            allow_lan_http: false,
            ca_cert_path: None,
            headers: BTreeMap::new(),
        };
        let capabilities =
            Capabilities::new(Vec::new()).map_err(|e| BridgeError::InvalidInput(e.to_string()))?;
        self.providers
            .put(&profile_ref, provider, &capabilities, key_change)?;
        Ok(())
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

    /// Previews and atomically installs an Agent Plugins 1.1.0 directory using digest verification.
    pub fn install_plugin(&self, path: &Path) -> Result<Vec<String>, BridgeError> {
        let preview = self.plugins.preview(path)?;
        let outcome = self.plugins.install(path, &preview.digest)?;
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
        if removed && let Ok(mut map) = self.plugin_diagnostics.lock() {
            map.remove(trimmed);
        }
        Ok(removed)
    }

    /// Registers or updates a remote `streamable-http` MCP server (zero fixed headers per ADR-0013).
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
        self.remote_mcp.put_server(id, spec, secret_change)?;
        Ok(())
    }

    /// Removes a remote MCP server, its secret, and its URL-bound allowlist entries.
    pub fn remove_remote_mcp(&self, name: &str) -> Result<bool, BridgeError> {
        Ok(self.remote_mcp.remove_server(name.trim())?)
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

    /// Submits an owner message through `byok_bot_collaboration::rules::decide_once`.
    pub fn submit_owner_message(
        &self,
        thread_id: &str,
        request_key: &str,
        message_key: Option<&str>,
        text: &str,
        now_ms: u64,
    ) -> Result<String, String> {
        self.remote_handler.submit_owner_message_inner(
            thread_id,
            request_key,
            message_key,
            text,
            now_ms,
        )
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

    /// Resolves a thread-bound approval atomically in SQLite and updates workspace state.
    pub async fn decide_thread_approval(
        &self,
        thread_id: &str,
        approval_id: &str,
        approve: bool,
        choice_label: &str,
    ) -> Result<(), BridgeError> {
        let attempt = self
            .remote_handler
            .workspace
            .lock()
            .ok()
            .and_then(|ws| {
                ws.threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .and_then(|t| t.bound_run.as_ref().map(|(_, a)| a.clone()))
            })
            .ok_or_else(|| BridgeError::Bootstrap("thread has no bound run".to_owned()))?;
        let verdict = if approve {
            ApprovalVerdict::Approve
        } else {
            ApprovalVerdict::Reject { reason: None }
        };
        let now_ms = self.app.environment.now();
        let _applied = self
            .decide_approval(&attempt, approval_id, verdict, now_ms)
            .await?;
        self.remote_handler.apply_approval_outcome_to_workspace(
            &attempt,
            approval_id,
            approve,
            choice_label,
            Some(thread_id),
        );
        Ok(())
    }

    /// Returns a complete snapshot combining workspace state, SQLite approvals, and remote view.
    pub async fn snapshot(&self) -> Result<HostUiSnapshot, StoreError> {
        let approvals = self.remote_handler.collect_bound_approvals().await?;
        let (threads, messages, live_steps, todos_by_turn) = self
            .remote_handler
            .workspace
            .lock()
            .ok()
            .map(|ws| {
                (
                    ws.threads
                        .iter()
                        .map(|t| HostThreadSnapshot {
                            id: t.id.clone(),
                            title: t.title.clone(),
                            subtitle: t.subtitle.clone(),
                            is_main: t.is_main,
                            status_slug: t.status_slug.clone(),
                            needs_you_reason: t.needs_you_reason.clone(),
                            review_seq: t.review_seq,
                            unread: t.unread,
                            active_turn_id: t.active_turn_id.clone(),
                            runtime_label: t.runtime_label.clone(),
                            tool_gate_supported: t.tool_gate_supported,
                        })
                        .collect(),
                    ws.messages
                        .iter()
                        .map(|m| HostMessageSnapshot {
                            key: m.key.clone(),
                            thread_id: m.thread_id.clone(),
                            request_key: m.request_key.clone(),
                            turn_id: m.turn_id.clone(),
                            author_kind: m.author_kind.clone(),
                            text: m.text.clone(),
                            delivery_note: m.delivery_note.clone(),
                            coalesced: m.coalesced,
                        })
                        .collect(),
                    ws.live_steps.clone(),
                    ws.todos_by_turn.clone(),
                )
            })
            .unwrap_or_default();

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

        let accounts = self.project_accounts(pairing.host_port_count);
        let providers = self.project_providers();
        let skills = self.project_skills();
        let plugins = self.project_plugins();
        let (mcp_servers, mcp_allowlist) = self.project_mcp();

        Ok(HostUiSnapshot {
            threads,
            messages,
            pending_approvals: approvals,
            live_steps,
            todos_by_turn,
            pairing,
            paired_phones,
            accounts,
            providers,
            skills,
            plugins,
            mcp_servers,
            mcp_allowlist,
        })
    }

    fn project_accounts(&self, host_port_count: u16) -> Vec<HostAccountSnapshot> {
        let mut out = vec![HostAccountSnapshot {
            id: "default".to_owned(),
            runtime: "personal-host".to_owned(),
            display_name: "Personal Host".to_owned(),
            active: true,
            paused: false,
            is_default: true,
            host_state: format!("In-process · {host_port_count} TCP ports"),
        }];
        for acct in self.accounts.list_managed(None) {
            let identity = acct.identity.email.as_deref().unwrap_or("managed account");
            out.push(HostAccountSnapshot {
                id: acct.id,
                runtime: acct.runtime.clone(),
                display_name: acct.label,
                active: !acct.paused,
                paused: acct.paused,
                is_default: false,
                host_state: format!("{} · {identity}", acct.runtime),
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
                    let protocol = match profile.provider.protocol {
                        Protocol::OpenAiChat => "openai-chat",
                        Protocol::OpenAiResponses => "openai-responses",
                        Protocol::AnthropicMessages => "anthropic-messages",
                        Protocol::GoogleGenerativeAi => "google-generative-ai",
                    };
                    let key_state = match profile.key {
                        KeyState::Stored => ProviderKeyState::Stored,
                        KeyState::Missing => ProviderKeyState::Missing,
                        KeyState::NotNeeded => ProviderKeyState::NotNeeded,
                    };
                    out.push(HostProviderSnapshot {
                        name: profile.binding.profile_ref.as_str().to_owned(),
                        protocol: protocol.to_owned(),
                        base_url: profile.provider.base_url,
                        model: profile.provider.model,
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
        let servers = match self.remote_mcp.list_servers() {
            Ok(list) => list
                .into_iter()
                .map(|srv| {
                    let auth_summary = match srv.auth {
                        RemoteAuth::None => "none".to_owned(),
                        RemoteAuth::BearerToken => "bearer".to_owned(),
                        RemoteAuth::ApiKey { header } => format!("api-key:{header}"),
                        RemoteAuth::OAuth { .. } => "oauth".to_owned(),
                    };
                    HostMcpServerSnapshot {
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

fn host_env_msg(num: u8, kind: &str, task_id: &str, payload: Value) -> Value {
    json!({
        "v": 9,
        "type": kind,
        "id": format!("00000000-0000-4000-8000-{num:012}"),
        "ts": "2027-01-15T08:00:00.000Z",
        "task_id": task_id,
        "payload": payload,
    })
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
