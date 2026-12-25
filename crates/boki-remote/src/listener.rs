//! Default-off, opt-in `127.0.0.1` `remote-port` HTTP/WebSocket listener and Host orchestrator.
//!
//! Provenance (TypeScript `byok-sdk`):
//! - `examples/desktop-bot-app/src/host/connect/mobile-listener.ts:1-518`.
//! - `examples/desktop-bot-app/src/host/connect/mobile-remote.ts:1-897`.
//!
//! Security invariants enforced before any crypto or store lookup:
//! - Default-off: no socket binds until [`MobileRemoteService::enable`] is explicitly called.
//! - Loopback-only: [`validate_bind_addr`] rejects any address other than `127.0.0.1`.
//! - `Host` header and `127.0.0.1` source IP are never treated as auth boundaries.
//! - Active-QR gate + listener-wide `429` pairing bucket run before body reads / crypto and NEVER
//!   consume or invalidate the active pairing QR.
//! - Full `byok_wire::direct_channel::HostSession` handshake, activation, padded AEAD frames, and
//!   signed `RevocationNotice` delivery on revocation (both mid-session and on subsequent handshakes).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use byok_platform::directory::{Directory, Kind};
use byok_wire::direct_channel::{
    ConfirmAnswer, DEFAULT_MAX_FRAMES_PER_KEY, FenceResult, HelloAnswer, HostKeys, HostSession,
    MAX_WIRE_FRAME_BYTES, PairingSecret, PhoneId, QrPayload, redeem,
};
use byok_wire::hpke::P256PublicKey;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use uuid::Uuid;

pub use crate::contract::{MOBILE_REMOTE_PAIR_PATH, MOBILE_REMOTE_WS_PATH};
use crate::contract::{PhoneRemoteMethod, validate_phone_call};
use crate::fence::{
    FenceError, PhoneCommitCoordinator, RevocationRecord, RevocationStore, SessionRevokeHook,
    is_valid_phone_id,
};
use crate::framing::{
    DEFAULT_MAX_HEAD_BYTES, DEFAULT_MAX_PAIR_BODY_BYTES, check_http_framing, is_upgrade_request,
    read_bounded_body, read_http_head, validate_ws_upgrade_headers,
};
use crate::rate_limit::{MobileAdmissionLimiterOptions, MobileAdmissionLimiters, RateLimitResult};
use crate::rng::OsRng;
use crate::sanitize::{sanitize_bridge_event, sanitize_call_result};

const DEFAULT_PAIRING_TTL_MS: u64 = 10 * 60 * 1000;
const DEFAULT_HANDSHAKE_WS_BYTES: usize = 64 * 1024;
const DEFAULT_MAX_PENDING_WS: usize = 32;
const DEFAULT_MAX_TOTAL_WS: usize = 64;
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_HEAD_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_ID_MAX_LEN: usize = 128;

/// Path `<root>/host/remote-port` matching `mobile-listener.ts:27-28`.
pub fn remote_port_path(host_storage_root: &Path) -> PathBuf {
    host_storage_root.join("host").join("remote-port")
}

/// Strictly rejects any bind IP other than `127.0.0.1` (`ADR-0079` D2).
pub fn validate_bind_addr(addr: IpAddr) -> Result<(), ListenerError> {
    if addr == IpAddr::V4(Ipv4Addr::LOCALHOST) {
        Ok(())
    } else {
        Err(ListenerError::NonLoopbackBind(addr))
    }
}

/// Errors returned by listener startup, pairing, or revocation orchestration.
#[derive(Debug, thiserror::Error)]
pub enum ListenerError {
    #[error(
        "Refusing to bind mobile remote listener to non-loopback address {0}; only 127.0.0.1 is allowed"
    )]
    NonLoopbackBind(IpAddr),
    #[error("Mobile remote control is disabled")]
    Disabled,
    #[error("Mobile remote service is closed")]
    Closed,
    #[error("Invalid remote port value: {0}")]
    InvalidPort(u16),
    #[error("Invalid pairing configuration: {0}")]
    InvalidPairing(String),
    #[error("Paired phone not found: {0}")]
    PhoneNotFound(String),
    #[error(transparent)]
    Fence(#[from] FenceError),
    #[error("I/O error on remote listener: {0}")]
    Io(#[from] io::Error),
}

/// Error returned by a host-supplied [`RemoteBridgeHandler`] implementation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRpcError {
    pub code: &'static str,
    pub setup_hint: Option<&'static str>,
}

impl RemoteRpcError {
    pub const fn new(code: &'static str) -> Self {
        Self {
            code,
            setup_hint: None,
        }
    }

    pub const fn forbidden(setup_hint: &'static str) -> Self {
        Self {
            code: "remote_method_forbidden",
            setup_hint: Some(setup_hint),
        }
    }
}

pub type RemoteRpcResult = Result<Value, RemoteRpcError>;

/// Host bridge callback receiving only validated [`PhoneRemoteMethod`] calls.
///
/// Mutating methods (`method.requires_commit_fence() == true`) are invoked strictly inside the
/// `PhoneCommitCoordinator` critical section for `phone_id`.
pub trait RemoteBridgeHandler: Send + Sync + 'static {
    fn call<'a>(
        &'a self,
        phone_id: &'a PhoneId,
        method: PhoneRemoteMethod,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = RemoteRpcResult> + Send + 'a>>;
}

/// Non-secret metadata for one paired phone stored in the Host's app store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedPhoneRecord {
    pub phone_id: String,
    pub label: String,
    pub signing_key_hex: String,
    pub paired_at_ms: u64,
    pub last_seen_at_ms: Option<u64>,
}

impl PairedPhoneRecord {
    pub fn signing_key(&self) -> Option<P256PublicKey> {
        decode_hex_65(&self.signing_key_hex).and_then(|b| P256PublicKey::from_bytes(&b).ok())
    }
}

/// Host-side paired-phone registry (public keys and non-secret metadata only; never private keys).
pub trait PairedPhoneStore: Send + Sync + 'static {
    fn get(&self, phone_id: &str) -> Option<PairedPhoneRecord>;
    fn list(&self) -> Vec<PairedPhoneRecord>;
    fn insert(&self, record: PairedPhoneRecord) -> Result<(), String>;
    fn delete(&self, phone_id: &str);
    fn touch_seen(&self, phone_id: &str, seen_at_ms: u64);
}

/// Simple thread-safe in-memory [`PairedPhoneStore`] suitable for tests and harnesses.
#[derive(Clone, Debug, Default)]
pub struct InMemoryPhoneStore {
    inner: Arc<Mutex<HashMap<String, PairedPhoneRecord>>>,
}

impl InMemoryPhoneStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl PairedPhoneStore for InMemoryPhoneStore {
    fn get(&self, phone_id: &str) -> Option<PairedPhoneRecord> {
        self.inner.lock().get(phone_id).cloned()
    }

    fn list(&self) -> Vec<PairedPhoneRecord> {
        self.inner.lock().values().cloned().collect()
    }

    fn insert(&self, record: PairedPhoneRecord) -> Result<(), String> {
        self.inner.lock().insert(record.phone_id.clone(), record);
        Ok(())
    }

    fn delete(&self, phone_id: &str) {
        self.inner.lock().remove(phone_id);
    }

    fn touch_seen(&self, phone_id: &str, seen_at_ms: u64) {
        if let Some(entry) = self.inner.lock().get_mut(phone_id) {
            entry.last_seen_at_ms = Some(seen_at_ms);
        }
    }
}

/// Durable storage for `<root>/host/remote-port` (mode `0600` on Unix via `byok_platform`).
#[derive(Clone, Debug)]
pub struct RemotePortStore {
    root: PathBuf,
}

impl RemotePortStore {
    pub fn new(host_storage_root: impl Into<PathBuf>) -> Self {
        Self {
            root: host_storage_root.into(),
        }
    }

    pub fn read(&self) -> Result<Option<u16>, ListenerError> {
        if !self.root.exists() {
            return Ok(None);
        }
        let root_dir = Directory::follow(&self.root)?;
        if matches!(root_dir.kind(Path::new("host")), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            return Ok(None);
        }
        let host_dir = root_dir.open_dir(Path::new("host"))?;
        match host_dir.kind(Path::new("remote-port")) {
            Ok(Kind::File) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Ok(_) => return Err(ListenerError::InvalidPort(0)),
            Err(e) => return Err(ListenerError::Io(e)),
        }
        let mut f = host_dir.open_file(Path::new("remote-port"))?;
        let mut raw = String::new();
        f.read_to_string(&mut raw)?;
        let port: u16 = raw
            .trim()
            .parse()
            .map_err(|_| ListenerError::InvalidPort(0))?;
        if port == 0 {
            return Err(ListenerError::InvalidPort(0));
        }
        Ok(Some(port))
    }

    pub fn write(&self, port: u16) -> Result<(), ListenerError> {
        if port == 0 {
            return Err(ListenerError::InvalidPort(port));
        }
        if !self.root.exists() {
            std::fs::create_dir_all(&self.root)?;
        }
        let root_dir = Directory::follow(&self.root)?;
        let host_dir = root_dir.create_dir_all(Path::new("host"))?;
        let temp_name = format!(".remote-port.{}.{}.tmp", std::process::id(), Uuid::new_v4());
        let temp_path = Path::new(&temp_name);
        let mut temp_file = host_dir.create_new_file(temp_path)?;
        let commit = (|| -> io::Result<()> {
            writeln!(temp_file, "{port}")?;
            temp_file.sync_all()?;
            drop(temp_file);
            host_dir.move_to(temp_path, &host_dir, Path::new("remote-port"))?;
            host_dir.sync()?;
            Ok(())
        })();
        if let Err(err) = commit {
            let _ = host_dir.remove_file(temp_path);
            return Err(ListenerError::Io(err));
        }
        Ok(())
    }
}

/// Broadcast publisher for Host `RemoteBridgeEvent`s pushed to active paired phones.
#[derive(Clone, Debug)]
pub struct RemoteEventSender {
    tx: broadcast::Sender<Value>,
}

impl RemoteEventSender {
    pub fn send(&self, event: Value) {
        let _ = self.tx.send(event);
    }
}

/// Configuration for [`MobileRemoteService`].
#[derive(Clone)]
pub struct ListenerConfig {
    /// Must always be `127.0.0.1` (non-loopback addresses are rejected fail-closed).
    pub bind_ip: IpAddr,
    /// Optional explicit port (`None` reads `<root>/host/remote-port` or binds ephemeral port `0`).
    pub port: Option<u16>,
    pub pairing_ttl_ms: u64,
    pub max_pair_body_bytes: usize,
    pub max_head_bytes: usize,
    pub max_handshake_ws_bytes: usize,
    pub max_pending_ws: usize,
    pub max_total_ws: usize,
    pub max_frames_per_key: u32,
    pub handshake_timeout: Duration,
    pub head_timeout: Duration,
    pub limiters: MobileAdmissionLimiterOptions,
    pub host_metadata: Map<String, Value>,
    pub now: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl std::fmt::Debug for ListenerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListenerConfig")
            .field("bind_ip", &self.bind_ip)
            .field("port", &self.port)
            .field("pairing_ttl_ms", &self.pairing_ttl_ms)
            .field("max_pair_body_bytes", &self.max_pair_body_bytes)
            .field("max_frames_per_key", &self.max_frames_per_key)
            .finish()
    }
}

impl Default for ListenerConfig {
    fn default() -> Self {
        Self {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: None,
            pairing_ttl_ms: DEFAULT_PAIRING_TTL_MS,
            max_pair_body_bytes: DEFAULT_MAX_PAIR_BODY_BYTES,
            max_head_bytes: DEFAULT_MAX_HEAD_BYTES,
            max_handshake_ws_bytes: DEFAULT_HANDSHAKE_WS_BYTES,
            max_pending_ws: DEFAULT_MAX_PENDING_WS,
            max_total_ws: DEFAULT_MAX_TOTAL_WS,
            max_frames_per_key: DEFAULT_MAX_FRAMES_PER_KEY,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            head_timeout: DEFAULT_HEAD_TIMEOUT,
            limiters: MobileAdmissionLimiterOptions::default(),
            host_metadata: Map::new(),
            now: Arc::new(crate::now_unix_ms),
        }
    }
}

/// Public snapshot of an active QR pairing window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivePairingView {
    pub pairing_id: String,
    pub host_url: String,
    pub qr_uri: String,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

/// Public status snapshot of [`MobileRemoteService`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MobileRemoteView {
    pub enabled: bool,
    pub listening: bool,
    pub port: Option<u16>,
    pub local_url: Option<String>,
    pub host_key_id: String,
    pub active_pairing: Option<ActivePairingView>,
    pub phones: Vec<PairedPhoneRecord>,
}

struct ActivePairing {
    pairing_id: String,
    qr: QrPayload,
    qr_uri: zeroize::Zeroizing<String>,
    created_at_ms: u64,
    expires_at_ms: u64,
    redeemed: bool,
}

struct RunningListener {
    port: u16,
    shutdown_tx: watch::Sender<bool>,
    accept_task: tokio::task::JoinHandle<()>,
}

struct SharedState {
    host_keys: Arc<HostKeys>,
    revocations: RevocationStore,
    coordinator: PhoneCommitCoordinator,
    phone_store: Arc<dyn PairedPhoneStore>,
    handler: Arc<dyn RemoteBridgeHandler>,
    limiters: Arc<MobileAdmissionLimiters>,
    events_tx: broadcast::Sender<Value>,
    changes_tx: watch::Sender<u64>,
    config: ListenerConfig,
    active_pairing: Mutex<Option<ActivePairing>>,
    ws_counts: Mutex<WsCounts>,
    enabled: Mutex<bool>,
}

#[derive(Default)]
struct WsCounts {
    total: usize,
    pending: usize,
}

/// Default-off, opt-in mobile remote control listener and orchestrator.
pub struct MobileRemoteService {
    port_store: RemotePortStore,
    shared: Arc<SharedState>,
    running: tokio::sync::Mutex<Option<RunningListener>>,
}

impl std::fmt::Debug for MobileRemoteService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MobileRemoteService")
            .field("host_key_id", &self.shared.host_keys.identity().id())
            .field("enabled", &*self.shared.enabled.lock())
            .finish()
    }
}

impl MobileRemoteService {
    /// Creates a new **disabled** (zero sockets bound) service.
    ///
    /// Opens `<host_storage_root>/remote/revocations.json` immediately and pre-fences every
    /// persisted revocation in `coordinator`, pruning any resurrected rows in `phone_store`.
    pub fn new(
        host_storage_root: impl Into<PathBuf>,
        host_keys: Arc<HostKeys>,
        phone_store: Arc<dyn PairedPhoneStore>,
        handler: Arc<dyn RemoteBridgeHandler>,
        config: ListenerConfig,
    ) -> Result<Self, ListenerError> {
        let root = host_storage_root.into();
        let revocations = RevocationStore::open(&root)?;
        let coordinator = PhoneCommitCoordinator::new();
        let revoked_ids = revocations.revoked_phone_ids();
        coordinator.mark_revoked(&revoked_ids);
        for id in &revoked_ids {
            phone_store.delete(id);
        }

        let mut limiter_opts = config.limiters.clone();
        if limiter_opts.now.is_none() {
            limiter_opts.now = Some(Arc::clone(&config.now));
        }
        let limiters = Arc::new(MobileAdmissionLimiters::new(limiter_opts));
        let (events_tx, _) = broadcast::channel(256);
        let (changes_tx, _) = watch::channel(0u64);

        Ok(Self {
            port_store: RemotePortStore::new(root),
            shared: Arc::new(SharedState {
                host_keys,
                revocations,
                coordinator,
                phone_store,
                handler,
                limiters,
                events_tx,
                changes_tx,
                config,
                active_pairing: Mutex::new(None),
                ws_counts: Mutex::new(WsCounts::default()),
                enabled: Mutex::new(false),
            }),
            running: tokio::sync::Mutex::new(None),
        })
    }

    pub fn coordinator(&self) -> &PhoneCommitCoordinator {
        &self.shared.coordinator
    }

    pub fn revocations(&self) -> &RevocationStore {
        &self.shared.revocations
    }

    pub fn event_sender(&self) -> RemoteEventSender {
        RemoteEventSender {
            tx: self.shared.events_tx.clone(),
        }
    }

    /// Subscribes to monotonic change notifications emitted on enable/disable, pairing QR
    /// mint/cancel/redemption, and phone revocation.
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.shared.changes_tx.subscribe()
    }

    pub fn host_keys(&self) -> &Arc<HostKeys> {
        &self.shared.host_keys
    }

    /// Explicitly binds the `127.0.0.1` remote listener (opt-in; off by default).
    pub async fn enable(&self) -> Result<SocketAddr, ListenerError> {
        validate_bind_addr(self.shared.config.bind_ip)?;
        let mut guard = self.running.lock().await;
        if let Some(existing) = guard.as_ref() {
            return Ok(SocketAddr::new(self.shared.config.bind_ip, existing.port));
        }

        let chosen_port = match self.shared.config.port {
            Some(p) => p,
            None => self.port_store.read()?.unwrap_or(0),
        };
        let bind_addr = SocketAddr::new(self.shared.config.bind_ip, chosen_port);
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;
        self.port_store.write(local_addr.port())?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let shared = Arc::clone(&self.shared);
        *shared.enabled.lock() = true;
        let accept_task = tokio::spawn(accept_loop(listener, shared, shutdown_rx));
        *guard = Some(RunningListener {
            port: local_addr.port(),
            shutdown_tx,
            accept_task,
        });
        self.shared
            .changes_tx
            .send_modify(|v| *v = v.wrapping_add(1));
        Ok(local_addr)
    }

    /// Immediately stops accepting connections, clears any active QR, and tears down all live
    /// phone sessions (wiping their session keys).
    pub async fn disable(&self) {
        *self.shared.enabled.lock() = false;
        self.clear_active_pairing();
        let running = self.running.lock().await.take();
        if let Some(running) = running {
            let _ = running.shutdown_tx.send(true);
            running.accept_task.abort();
            let _ = running.accept_task.await;
        }
    }

    pub fn view(&self) -> MobileRemoteView {
        let enabled = *self.shared.enabled.lock();
        let port = self
            .running
            .try_lock()
            .ok()
            .and_then(|g| g.as_ref().map(|r| r.port));
        let active_pairing = self.current_active_pairing_view();
        MobileRemoteView {
            enabled,
            listening: port.is_some(),
            port,
            local_url: port.map(|p| format!("http://127.0.0.1:{p}")),
            host_key_id: self.shared.host_keys.identity().id().to_string(),
            active_pairing,
            phones: self.shared.phone_store.list(),
        }
    }

    /// Opens a fresh single-use pairing QR window while remote control is enabled.
    pub fn start_pairing(&self, host_url: &str) -> Result<ActivePairingView, ListenerError> {
        if !*self.shared.enabled.lock() {
            return Err(ListenerError::Disabled);
        }
        let mut rng = OsRng;
        let secret = PairingSecret::generate(&mut rng);
        let qr = QrPayload::new(host_url, self.shared.host_keys.identity().clone(), secret)
            .map_err(|e| ListenerError::InvalidPairing(e.to_string()))?;
        let qr_uri = qr.to_uri();
        let created_at_ms = (self.shared.config.now)();
        let expires_at_ms = created_at_ms.saturating_add(self.shared.config.pairing_ttl_ms);
        let pairing_id = Uuid::new_v4().to_string();
        let view = ActivePairingView {
            pairing_id: pairing_id.clone(),
            host_url: qr.host_url().to_owned(),
            qr_uri: qr_uri.as_str().to_owned(),
            created_at_ms,
            expires_at_ms,
        };
        *self.shared.active_pairing.lock() = Some(ActivePairing {
            pairing_id,
            qr,
            qr_uri,
            created_at_ms,
            expires_at_ms,
            redeemed: false,
        });
        self.shared
            .changes_tx
            .send_modify(|v| *v = v.wrapping_add(1));
        Ok(view)
    }

    pub fn cancel_pairing(&self) {
        self.clear_active_pairing();
    }

    pub fn has_active_pairing(&self) -> bool {
        self.current_active_pairing_view().is_some()
    }

    /// Revokes a paired phone atomically via [`PhoneCommitCoordinator::begin_revocation`].
    pub async fn revoke_phone(&self, phone_id: &str) -> Result<RevocationRecord, ListenerError> {
        let existing = self.shared.phone_store.get(phone_id);
        let already = self.shared.revocations.get(phone_id);
        if existing.is_none() && already.is_none() {
            return Err(ListenerError::PhoneNotFound(phone_id.to_owned()));
        }
        let signing_key = existing.as_ref().and_then(PairedPhoneRecord::signing_key);
        let revoked_at_ms = (self.shared.config.now)();
        let store = Arc::clone(&self.shared.phone_store);
        let phone_id_owned = phone_id.to_owned();
        let record = self
            .shared
            .coordinator
            .begin_revocation(
                &self.shared.revocations,
                phone_id,
                revoked_at_ms,
                signing_key,
                move || store.delete(&phone_id_owned),
            )
            .await?;
        self.shared
            .changes_tx
            .send_modify(|v| *v = v.wrapping_add(1));
        Ok(record)
    }

    fn clear_active_pairing(&self) {
        *self.shared.active_pairing.lock() = None;
        self.shared
            .changes_tx
            .send_modify(|v| *v = v.wrapping_add(1));
    }

    fn current_active_pairing_view(&self) -> Option<ActivePairingView> {
        let now = (self.shared.config.now)();
        let mut guard = self.shared.active_pairing.lock();
        let active = guard.as_ref()?;
        if active.redeemed || now > active.expires_at_ms {
            *guard = None;
            return None;
        }
        Some(ActivePairingView {
            pairing_id: active.pairing_id.clone(),
            host_url: active.qr.host_url().to_owned(),
            qr_uri: active.qr_uri.as_str().to_owned(),
            created_at_ms: active.created_at_ms,
            expires_at_ms: active.expires_at_ms,
        })
    }
}

async fn accept_loop(
    listener: TcpListener,
    shared: Arc<SharedState>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _peer)) = accepted else {
                    break;
                };
                let conn_shared = Arc::clone(&shared);
                let conn_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    let _ = handle_connection(stream, conn_shared, conn_shutdown).await;
                });
            }
        }
    }
}

async fn handle_connection(
    stream: TcpStream,
    shared: Arc<SharedState>,
    shutdown_rx: watch::Receiver<bool>,
) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    let head = match tokio::time::timeout(
        shared.config.head_timeout,
        read_http_head(&mut reader, shared.config.max_head_bytes),
    )
    .await
    {
        Ok(Ok(Some(req))) => req,
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(status)) => {
            return write_empty(reader.get_mut(), status, &[]).await;
        }
        Err(_) => {
            return write_empty(reader.get_mut(), 408, &[]).await;
        }
    };

    let upgrade = is_upgrade_request(&head.headers);
    let max_body = if upgrade {
        0
    } else {
        shared.config.max_pair_body_bytes
    };
    let pathname = match check_http_framing(&head, max_body, upgrade) {
        Ok(path) => path,
        Err(status) => return write_empty(reader.get_mut(), status, &[]).await,
    };

    if upgrade {
        if head.method != "GET" {
            return write_empty(reader.get_mut(), 405, &[("Allow", "GET")]).await;
        }
        if pathname != MOBILE_REMOTE_WS_PATH {
            return write_empty(reader.get_mut(), 404, &[]).await;
        }
        let Some(ws_key) = validate_ws_upgrade_headers(&head.headers) else {
            return write_empty(reader.get_mut(), 400, &[]).await;
        };
        if let RateLimitResult::Limited {
            retry_after_seconds,
            ..
        } = shared.limiters.consume_handshake_upgrade()
        {
            let retry = retry_after_seconds.to_string();
            return write_empty(reader.get_mut(), 429, &[("Retry-After", retry.as_str())]).await;
        }
        let admitted = {
            let mut counts = shared.ws_counts.lock();
            if counts.total >= shared.config.max_total_ws
                || counts.pending >= shared.config.max_pending_ws
            {
                false
            } else {
                counts.total += 1;
                counts.pending += 1;
                true
            }
        };
        if !admitted {
            return write_empty(reader.get_mut(), 429, &[("Retry-After", "1")]).await;
        }
        let _guard = WsCountGuard {
            shared: Arc::clone(&shared),
            pending_released: false,
        };
        let accept = derive_accept_key(ws_key.as_bytes());
        let mut stream = reader.into_inner();
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\
             Cache-Control: no-store\r\n\r\n"
        );
        stream.write_all(response.as_bytes()).await?;
        stream.flush().await?;

        let mut ws_cfg = WebSocketConfig::default();
        ws_cfg.max_message_size = Some(shared.config.max_handshake_ws_bytes);
        ws_cfg.max_frame_size = Some(shared.config.max_handshake_ws_bytes);
        let ws = WebSocketStream::from_raw_socket(stream, Role::Server, Some(ws_cfg)).await;
        handle_ws_session(ws, shared, _guard, shutdown_rx).await;
        return Ok(());
    }

    if pathname == MOBILE_REMOTE_WS_PATH {
        if head.method != "GET" {
            return write_empty(reader.get_mut(), 405, &[("Allow", "GET")]).await;
        }
        return write_empty(reader.get_mut(), 426, &[("Upgrade", "websocket")]).await;
    }

    if pathname != MOBILE_REMOTE_PAIR_PATH {
        return write_empty(reader.get_mut(), 404, &[]).await;
    }
    if head.method != "POST" {
        return write_empty(reader.get_mut(), 405, &[("Allow", "POST")]).await;
    }

    // Active-QR gate BEFORE reading body, crypto, or store access.
    if !has_live_pairing(&shared) {
        return write_json(
            reader.get_mut(),
            404,
            &json!({ "error": "pairing_inactive" }),
            &[],
        )
        .await;
    }

    // Mandatory listener-wide pairing bucket BEFORE body read / crypto; NEVER consumes or
    // invalidates the active pairing QR (`ADR-0079` D3).
    if let RateLimitResult::Limited {
        retry_after_ms,
        retry_after_seconds,
    } = shared.limiters.consume_pairing_attempt()
    {
        let retry = retry_after_seconds.to_string();
        return write_json(
            reader.get_mut(),
            429,
            &json!({ "error": "rate_limit_exceeded", "retryAfterMs": retry_after_ms }),
            &[("Retry-After", retry.as_str())],
        )
        .await;
    }

    let body = match read_bounded_body(
        &mut reader,
        &head.headers,
        shared.config.max_pair_body_bytes,
    )
    .await
    {
        Ok(b) => b,
        Err(status) => return write_empty(reader.get_mut(), status, &[]).await,
    };
    let raw_text = match std::str::from_utf8(&body) {
        Ok(s) => s,
        Err(_) => {
            return write_json(
                reader.get_mut(),
                400,
                &json!({ "error": "invalid_json" }),
                &[],
            )
            .await;
        }
    };

    let (status, resp_body) = handle_pair_request(&shared, raw_text);
    write_raw_json(reader.get_mut(), status, &resp_body, &[]).await
}

fn has_live_pairing(shared: &SharedState) -> bool {
    let now = (shared.config.now)();
    let mut guard = shared.active_pairing.lock();
    let Some(active) = guard.as_ref() else {
        return false;
    };
    if active.redeemed || now > active.expires_at_ms {
        *guard = None;
        return false;
    }
    true
}

fn handle_pair_request(shared: &SharedState, raw_request_json: &str) -> (u16, String) {
    let now = (shared.config.now)();
    let (qr_snapshot, expires_at_ms, pairing_id) = {
        let mut guard = shared.active_pairing.lock();
        let Some(active) = guard.as_ref() else {
            return (404, r#"{"error":"pairing_inactive"}"#.to_owned());
        };
        if active.redeemed || now > active.expires_at_ms {
            *guard = None;
            return (404, r#"{"error":"pairing_inactive"}"#.to_owned());
        }
        (
            active.qr.clone(),
            active.expires_at_ms,
            active.pairing_id.clone(),
        )
    };

    let redemption = match redeem(
        raw_request_json,
        &shared.host_keys,
        &qr_snapshot,
        expires_at_ms,
        shared.config.host_metadata.clone(),
        now,
    ) {
        Ok(r) => r,
        Err(byok_wire::direct_channel::Error::PairingExpired) => {
            let mut guard = shared.active_pairing.lock();
            if guard.as_ref().is_some_and(|a| a.pairing_id == pairing_id) {
                *guard = None;
            }
            return (410, r#"{"error":"pairing_expired"}"#.to_owned());
        }
        Err(_) => {
            // Invalid pairing attempts NEVER consume or invalidate the active QR.
            return (403, r#"{"error":"pairing_invalid"}"#.to_owned());
        }
    };

    let phone_id_str = redemption.phone_id().to_string();
    if shared.revocations.is_revoked(&phone_id_str) || shared.coordinator.is_fenced(&phone_id_str) {
        return (409, r#"{"error":"phone_revoked"}"#.to_owned());
    }

    // Atomic single-use redemption + phone registration.
    let committed_at_ms = {
        let mut guard = shared.active_pairing.lock();
        let Some(active) = guard.as_mut() else {
            return (404, r#"{"error":"pairing_inactive"}"#.to_owned());
        };
        if active.pairing_id != pairing_id
            || active.redeemed
            || (shared.config.now)() > active.expires_at_ms
        {
            return (404, r#"{"error":"pairing_inactive"}"#.to_owned());
        }
        let record = PairedPhoneRecord {
            phone_id: phone_id_str,
            label: redemption.phone_label().to_owned(),
            signing_key_hex: encode_hex_65(redemption.phone_key()),
            paired_at_ms: (shared.config.now)(),
            last_seen_at_ms: None,
        };
        if shared.phone_store.insert(record).is_err() {
            return (500, r#"{"error":"store_failed"}"#.to_owned());
        }
        active.redeemed = true;
        let ts = (shared.config.now)();
        *guard = None;
        shared.changes_tx.send_modify(|v| *v = v.wrapping_add(1));
        ts
    };

    match redemption.confirm(committed_at_ms) {
        Ok(confirmation_json) => (200, confirmation_json),
        Err(_) => (500, r#"{"error":"pairing_confirm_failed"}"#.to_owned()),
    }
}

struct WsCountGuard {
    shared: Arc<SharedState>,
    pending_released: bool,
}

impl WsCountGuard {
    fn release_pending(&mut self) {
        if !self.pending_released {
            self.pending_released = true;
            let mut counts = self.shared.ws_counts.lock();
            counts.pending = counts.pending.saturating_sub(1);
        }
    }
}

impl Drop for WsCountGuard {
    fn drop(&mut self) {
        let mut counts = self.shared.ws_counts.lock();
        if !self.pending_released {
            counts.pending = counts.pending.saturating_sub(1);
        }
        counts.total = counts.total.saturating_sub(1);
    }
}

struct CloseSignalHook {
    tx: watch::Sender<Option<u64>>,
}

impl SessionRevokeHook for CloseSignalHook {
    fn on_revoked(&self, revoked_at_ms: u64) {
        let _ = self.tx.send(Some(revoked_at_ms));
    }
}

async fn handle_ws_session(
    ws: WebSocketStream<TcpStream>,
    shared: Arc<SharedState>,
    mut count_guard: WsCountGuard,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let (mut sink, mut stream) = ws.split();
    let mut rng = OsRng;
    let (mut host_session, challenge) = match HostSession::new(
        Arc::clone(&shared.host_keys),
        (shared.config.now)(),
        &mut rng,
    ) {
        Ok(pair) => pair,
        Err(_) => return,
    };

    if sink.send(WsMessage::Text(challenge.into())).await.is_err() {
        return;
    }

    // Step 1: Receive ClientHello within handshake timeout.
    let hello_text =
        match tokio::time::timeout(shared.config.handshake_timeout, stream.next()).await {
            Ok(Some(Ok(WsMessage::Text(t)))) => t.to_string(),
            _ => {
                host_session.close();
                let _ = close_ws(&mut sink, 1008, "handshake_rejected").await;
                return;
            }
        };

    // Pre-crypto & pre-store claimed phoneId extraction + rate limit.
    let Some(claimed_phone_id) = extract_claimed_phone_id(&hello_text) else {
        host_session.close();
        let _ = close_ws(&mut sink, 1008, "handshake_rejected").await;
        return;
    };
    if let RateLimitResult::Limited { .. } =
        shared.limiters.consume_handshake_phone(&claimed_phone_id)
    {
        host_session.close();
        let _ = close_ws(&mut sink, 4429, "rate_limit_exceeded").await;
        return;
    }

    let phone_id = match host_session.receive_hello(&hello_text, (shared.config.now)()) {
        Ok(id) => id,
        Err(_) => {
            host_session.close();
            let _ = close_ws(&mut sink, 1008, "handshake_rejected").await;
            return;
        }
    };
    let phone_id_str = phone_id.to_string();
    let active_key = shared
        .phone_store
        .get(&phone_id_str)
        .and_then(|r| r.signing_key());
    // Revocation store ALWAYS takes priority over restored snapshot rows.
    let status = shared.revocations.phone_status(&phone_id, active_key);

    let answer = match host_session.answer_hello(status, shared.config.max_frames_per_key, &mut rng)
    {
        Ok(a) => a,
        Err(_) => {
            host_session.close();
            let _ = close_ws(&mut sink, 1008, "handshake_rejected").await;
            return;
        }
    };
    match answer {
        HelloAnswer::RevocationNotice(notice) => {
            let _ = sink.send(WsMessage::Text(notice.into())).await;
            let _ = close_ws(&mut sink, 4403, "revoked").await;
            host_session.close();
            return;
        }
        HelloAnswer::ServerHello(msg) => {
            if sink.send(WsMessage::Text(msg.into())).await.is_err() {
                host_session.close();
                return;
            }
        }
    }

    // Step 2: Receive ClientConfirm.
    let confirm_text =
        match tokio::time::timeout(shared.config.handshake_timeout, stream.next()).await {
            Ok(Some(Ok(WsMessage::Text(t)))) => t.to_string(),
            _ => {
                host_session.close();
                let _ = close_ws(&mut sink, 1008, "handshake_rejected").await;
                return;
            }
        };
    if host_session.receive_confirm(&confirm_text).is_err() {
        host_session.close();
        let _ = close_ws(&mut sink, 1008, "handshake_rejected").await;
        return;
    }

    // Step 3: Atomic session registration + revocation fence check.
    let (hook_tx, mut hook_rx) = watch::channel(None);
    let registration = if shared.revocations.is_revoked(&phone_id_str)
        || shared.phone_store.get(&phone_id_str).is_none()
        || !*shared.enabled.lock()
    {
        None
    } else {
        shared
            .coordinator
            .register_session(
                &phone_id_str,
                Arc::new(CloseSignalHook {
                    tx: hook_tx.clone(),
                }),
            )
            .ok()
    };

    let fence_result = if let Some(entry) = shared.revocations.get(&phone_id_str) {
        FenceResult::Revoked {
            revoked_at_ms: entry.revoked_at_ms,
        }
    } else if registration.is_some() {
        FenceResult::Registered
    } else {
        FenceResult::Refused
    };

    let activate_msg = match host_session.activate(fence_result) {
        Ok(ConfirmAnswer::ServerActivate(msg)) => msg,
        Ok(ConfirmAnswer::RevocationNotice(notice)) => {
            let _ = sink.send(WsMessage::Text(notice.into())).await;
            let _ = close_ws(&mut sink, 4403, "revoked").await;
            host_session.close();
            return;
        }
        Err(_) => {
            let _ = close_ws(&mut sink, 1008, "handshake_rejected").await;
            host_session.close();
            return;
        }
    };
    let Some(_reg) = registration else {
        host_session.close();
        return;
    };

    count_guard.release_pending();
    shared
        .phone_store
        .touch_seen(&phone_id_str, (shared.config.now)());

    // Activation message MUST precede any encrypted application frame.
    if sink
        .send(WsMessage::Text(activate_msg.into()))
        .await
        .is_err()
    {
        host_session.close();
        return;
    }

    let mut events_rx = shared.events_tx.subscribe();
    let (reply_tx, mut reply_rx) = mpsc::channel::<Value>(64);
    let mut reg_abort = _reg.abort_receiver();

    loop {
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                let is_shutdown = *shutdown_rx.borrow();
                if is_shutdown {
                    host_session.close();
                    let _ = close_ws(&mut sink, 1001, "remote_disabled").await;
                    break;
                }
            }
            _ = reg_abort.changed() => {
                let revoked_at = *reg_abort.borrow();
                if let Some(revoked_at_ms) = revoked_at {
                    send_revocation_and_close(&mut host_session, &mut sink, revoked_at_ms).await;
                    break;
                }
            }
            _ = hook_rx.changed() => {
                let revoked_at = *hook_rx.borrow();
                if let Some(revoked_at_ms) = revoked_at {
                    send_revocation_and_close(&mut host_session, &mut sink, revoked_at_ms).await;
                    break;
                }
            }
            maybe_reply = reply_rx.recv() => {
                let Some(frame_json) = maybe_reply else {
                    continue;
                };
                if _reg.is_revoked() || shared.revocations.is_revoked(&phone_id_str) || shared.coordinator.is_fenced(&phone_id_str) {
                    let ts = (*reg_abort.borrow()).unwrap_or_else(|| (shared.config.now)());
                    send_revocation_and_close(&mut host_session, &mut sink, ts).await;
                    break;
                }
                let Ok(bytes) = serde_json::to_vec(&frame_json) else {
                    continue;
                };
                if bytes.len() > MAX_WIRE_FRAME_BYTES {
                    continue;
                }
                let Ok(sealed) = host_session.seal_frame(&bytes) else {
                    host_session.close();
                    break;
                };
                if _reg.is_revoked() || shared.coordinator.is_fenced(&phone_id_str) {
                    let ts = (*reg_abort.borrow()).unwrap_or_else(|| (shared.config.now)());
                    send_revocation_and_close(&mut host_session, &mut sink, ts).await;
                    break;
                }
                if sink.send(WsMessage::Binary(sealed.into())).await.is_err() {
                    break;
                }
            }
            evt = events_rx.recv() => {
                let raw_event = match evt {
                    Ok(v) => v,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let Some(sanitized) = sanitize_bridge_event(&raw_event) else {
                    continue;
                };
                if _reg.is_revoked() || shared.revocations.is_revoked(&phone_id_str) || shared.coordinator.is_fenced(&phone_id_str) {
                    break;
                }
                let frame = json!({ "kind": "event", "event": sanitized });
                let Ok(bytes) = serde_json::to_vec(&frame) else {
                    continue;
                };
                let Ok(sealed) = host_session.seal_frame(&bytes) else {
                    host_session.close();
                    break;
                };
                if sink.send(WsMessage::Binary(sealed.into())).await.is_err() {
                    break;
                }
            }
            incoming = stream.next() => {
                let Some(Ok(msg)) = incoming else {
                    break;
                };
                let ciphertext = match msg {
                    WsMessage::Binary(b) => b,
                    WsMessage::Ping(p) => {
                        let _ = sink.send(WsMessage::Pong(p)).await;
                        continue;
                    }
                    WsMessage::Pong(_) => continue,
                    WsMessage::Close(_) => break,
                    WsMessage::Text(_) | WsMessage::Frame(_) => {
                        let _ = close_ws(&mut sink, 1002, "expected_binary").await;
                        break;
                    }
                };
                if _reg.is_revoked() || shared.revocations.is_revoked(&phone_id_str) || shared.coordinator.is_fenced(&phone_id_str) {
                    let ts = (*reg_abort.borrow()).unwrap_or_else(|| (shared.config.now)());
                    send_revocation_and_close(&mut host_session, &mut sink, ts).await;
                    break;
                }
                if let RateLimitResult::Limited { .. } =
                    shared.limiters.consume_authenticated_frame(&phone_id_str)
                {
                    let _ = close_ws(&mut sink, 4429, "rate_limit_exceeded").await;
                    break;
                }
                let plaintext = match host_session.open_frame(&ciphertext) {
                    Ok(pt) => pt,
                    Err(_) => {
                        let _ = close_ws(&mut sink, 1008, "invalid_frame").await;
                        break;
                    }
                };
                let parsed: Value = match serde_json::from_slice(&plaintext) {
                    Ok(v) => v,
                    Err(_) => {
                        let _ = close_ws(&mut sink, 1008, "invalid_rpc").await;
                        break;
                    }
                };
                let Some((req_id, method_name, params)) = parse_rpc_request(&parsed) else {
                    let _ = close_ws(&mut sink, 1008, "invalid_rpc").await;
                    break;
                };

                let validated = match validate_phone_call(&method_name, &params) {
                    Ok(m) => m,
                    Err(refusal) => {
                        let result = json!({
                            "kind": "rpc_result",
                            "id": req_id,
                            "method": method_name,
                            "result": match refusal.setup_hint() {
                                Some(hint) => json!({
                                    "ok": false,
                                    "code": refusal.code(),
                                    "message": refusal.to_string(),
                                    "setupHint": hint,
                                }),
                                None => json!({
                                    "ok": false,
                                    "code": refusal.code(),
                                    "message": refusal.to_string(),
                                }),
                            }
                        });
                        let _ = reply_tx.send(result).await;
                        continue;
                    }
                };

                let call_shared = Arc::clone(&shared);
                let call_phone_id = phone_id;
                let call_phone_id_str = phone_id_str.clone();
                let call_reply_tx = reply_tx.clone();
                tokio::spawn(async move {
                    let outcome = dispatch_rpc(
                        &call_shared,
                        &call_phone_id,
                        &call_phone_id_str,
                        validated,
                        params,
                    )
                    .await;
                    if let Some(sanitized) = outcome {
                        let _ = call_reply_tx
                            .send(json!({
                                "kind": "rpc_result",
                                "id": req_id,
                                "method": method_name,
                                "result": sanitized,
                            }))
                            .await;
                    }
                });
            }
        }
    }

    host_session.close();
}

async fn dispatch_rpc(
    shared: &SharedState,
    phone_id: &PhoneId,
    phone_id_str: &str,
    method: PhoneRemoteMethod,
    params: Value,
) -> Option<Value> {
    if shared.coordinator.check_authorized(phone_id_str).is_err()
        || shared.revocations.is_revoked(phone_id_str)
    {
        return None;
    }

    let raw_result = if method.requires_commit_fence() {
        let handler = Arc::clone(&shared.handler);
        let pid = *phone_id;
        match shared
            .coordinator
            .run_write(phone_id_str, || async move {
                handler.call(&pid, method, params).await
            })
            .await
        {
            Ok(res) => res,
            Err(_) => return None,
        }
    } else {
        shared.handler.call(phone_id, method, params).await
    };

    if shared.coordinator.check_authorized(phone_id_str).is_err()
        || shared.revocations.is_revoked(phone_id_str)
    {
        return None;
    }

    let projected = match raw_result {
        Ok(val) => sanitize_call_result(method, Ok(val)),
        Err(err) => sanitize_call_result(method, Err((err.code, err.setup_hint))),
    };
    Some(projected)
}

async fn send_revocation_and_close(
    host_session: &mut HostSession,
    sink: &mut futures_util::stream::SplitSink<WebSocketStream<TcpStream>, WsMessage>,
    revoked_at_ms: u64,
) {
    if let Ok(notice) = host_session.revoke(revoked_at_ms) {
        let _ = sink.send(WsMessage::Text(notice.into())).await;
    } else {
        host_session.close();
    }
    let _ = close_ws(sink, 4403, "revoked").await;
}

async fn close_ws(
    sink: &mut futures_util::stream::SplitSink<WebSocketStream<TcpStream>, WsMessage>,
    code: u16,
    reason: &str,
) -> io::Result<()> {
    let _ = sink
        .send(WsMessage::Close(Some(CloseFrame {
            code: CloseCode::from(code),
            reason: reason.to_owned().into(),
        })))
        .await;
    let _ = sink.close().await;
    Ok(())
}

fn parse_rpc_request(value: &Value) -> Option<(Value, String, Value)> {
    let obj = value.as_object()?;
    if obj.get("kind")?.as_str()? != "rpc" {
        return None;
    }
    let method = obj.get("method")?.as_str()?;
    if method.is_empty() || method.len() > REQUEST_ID_MAX_LEN {
        return None;
    }
    let id = match obj.get("id")? {
        Value::String(s) if !s.is_empty() && s.len() <= REQUEST_ID_MAX_LEN => {
            Value::String(s.clone())
        }
        Value::Number(n) if n.is_i64() || n.is_u64() => Value::Number(n.clone()),
        Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::String(_)
        | Value::Array(_)
        | Value::Object(_) => {
            return None;
        }
    };
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    Some((id, method.to_owned(), params))
}

fn extract_claimed_phone_id(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    let obj = value.as_object()?;
    if obj.get("type")?.as_str()? != "client_hello" {
        return None;
    }
    let raw = obj.get("phoneId")?.as_str()?;
    if is_valid_phone_id(raw) {
        Some(raw.to_owned())
    } else {
        None
    }
}

async fn write_empty(
    stream: &mut TcpStream,
    status: u16,
    extra: &[(&str, &str)],
) -> io::Result<()> {
    let reason = status_reason(status);
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\
         Content-Length: 0\r\n"
    );
    for (k, v) in extra {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.flush().await
}

async fn write_json(
    stream: &mut TcpStream,
    status: u16,
    body: &Value,
    extra: &[(&str, &str)],
) -> io::Result<()> {
    let encoded = serde_json::to_string(body).unwrap_or_else(|_| "{}".to_owned());
    write_raw_json(stream, status, &encoded, extra).await
}

async fn write_raw_json(
    stream: &mut TcpStream,
    status: u16,
    encoded: &str,
    extra: &[(&str, &str)],
) -> io::Result<()> {
    let reason = status_reason(status);
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Connection: close\r\n\
         Content-Length: {}\r\n",
        encoded.len()
    );
    for (k, v) in extra {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(encoded.as_bytes()).await?;
    stream.flush().await
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        426 => "Upgrade Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn encode_hex_65(key: &P256PublicKey) -> String {
    let bytes = key.to_bytes();
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn decode_hex_65(hex: &str) -> Option<[u8; 65]> {
    if hex.len() != 130 || !hex.starts_with("04") {
        return None;
    }
    let mut out = [0u8; 65];
    for (idx, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[idx * 2..idx * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Ensures callers can verify that a `HashSet` of methods matches `PHONE_REMOTE_METHODS` verbatim.
pub fn allowed_method_set() -> HashSet<&'static str> {
    crate::contract::PHONE_REMOTE_METHODS
        .iter()
        .copied()
        .collect()
}
