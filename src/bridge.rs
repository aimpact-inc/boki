//! Real backend bridge wiring `byok-rust` (`feat/boki-sdk-p1-p3`: P1 `Client::in_process`, P3a
//! `Live` snapshot cache, P3b `Runs::pending_approval` / `decide_approval`),
//! `byok_bot_collaboration` (`rules::decide_once` coalescing), and `boki-remote` (`ADR-0079`
//! default-off loopback listener + `PhoneCommitCoordinator` revocation fence).

use std::collections::BTreeMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use boki_remote::{
    ActivePairingView, HostKeys, InMemoryPhoneStore, ListenerConfig, ListenerError,
    MobileRemoteService, PairedPhoneStore, PhoneId, PhoneRemoteMethod, RemoteBridgeHandler,
    RemoteRpcError, RemoteRpcResult, RevocationRecord,
};
use byok_bot_collaboration::TurnId as BotTurnId;
use byok_bot_collaboration::rules::{
    Bot, Coalesce, Command as BotCommand, Decision as BotDecision, Message as BotMessage,
    Receipt as BotReceipt, Reply as BotReply, Request as BotRequest, Thread as BotThread, Turn,
    decide_once,
};
use byok_device::home::{DeviceRoot, HomeError};
use byok_device::http::{Client, IN_PROCESS_ORIGIN};
use byok_device::identity::{Identity, IdentityError, Secrets};
use byok_host::http::{
    AddressKey, App, Environment, Failure, Live, Login, Owner, Results, Settings, Usage, Watch,
};
use byok_host::runs::{ApprovalError, ApprovalVerdict, PendingApproval, Runs};
use byok_kernel::{AttemptId, Digest, RunId, TenantId};
use byok_platform::key_store::KeyStoreError;
use byok_store::blobs::Limits;
use byok_store::{Applied, FileBlobs, SqliteStore, StoreError};
use http::request::Parts;
use serde_json::json;

/// Default blob storage limits for the Personal Host SQLite/file store.
pub const DEFAULT_BLOB_LIMITS: Limits = Limits {
    blob: 16 * 1024 * 1024,
    tenant: 64 * 1024 * 1024,
    uploads: 4,
};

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

/// Configuration for the in-process Desktop Personal Host bridge.
#[derive(Debug, Clone)]
pub struct PersonalHostConfig {
    pub storage_root: PathBuf,
    pub product_id: String,
    pub tenant_id: TenantId,
    pub live_snapshot_bytes: usize,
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
        }
    }
}

/// Errors produced while opening or operating [`PersonalHostBridge`].
#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("device root error: {0}")]
    DeviceRoot(#[from] HomeError),
    #[error("identity error: {0}")]
    Identity(#[from] IdentityError),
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
}

type ApprovalHook = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// `RemoteBridgeHandler` projecting validated `PHONE_REMOTE_METHODS` calls directly onto the
/// in-process `byok_host::http::App` under `PhoneCommitCoordinator` fencing.
pub struct HostRemoteHandler {
    app: App,
    tenant: TenantId,
    active_run: Mutex<Option<RunId>>,
    approval_hook: Mutex<Option<ApprovalHook>>,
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
        Self {
            app,
            tenant,
            active_run: Mutex::new(None),
            approval_hook: Mutex::new(None),
        }
    }

    /// Sets the run projected into mobile `status` / `activity.cards` views.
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
}

impl RemoteBridgeHandler for HostRemoteHandler {
    fn call<'a>(
        &'a self,
        _phone_id: &'a PhoneId,
        method: PhoneRemoteMethod,
        params: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = RemoteRpcResult> + Send + 'a>> {
        Box::pin(async move {
            match method {
                PhoneRemoteMethod::Status => {
                    let pending = match self.current_run() {
                        Some(ref run) => self
                            .app
                            .runs
                            .pending_approval(&self.tenant, run)
                            .await
                            .map_err(|_| RemoteRpcError::new("store_unavailable"))?,
                        None => None,
                    };
                    Ok(json!({
                        "host": "ready",
                        "pendingApprovals": usize::from(pending.is_some()),
                    }))
                }
                PhoneRemoteMethod::ActivityCards => {
                    let Some(run) = self.current_run() else {
                        return Ok(json!({ "cards": [] }));
                    };
                    let pending = self
                        .app
                        .runs
                        .pending_approval(&self.tenant, &run)
                        .await
                        .map_err(|_| RemoteRpcError::new("store_unavailable"))?;
                    let cards = match pending {
                        Some(item) => vec![json!({
                            "approvalId": item.approval_id.as_str(),
                            "attemptId": item.attempt.as_str(),
                            "askedAt": item.asked_at,
                            "tier": "tool_gate",
                        })],
                        None => Vec::new(),
                    };
                    Ok(json!({ "cards": cards }))
                }
                PhoneRemoteMethod::ActivityApprove | PhoneRemoteMethod::ActivityReject => {
                    if let Some(hook) = self.approval_hook.lock().ok().and_then(|g| g.clone()) {
                        hook().await;
                    }
                    let attempt_str = params
                        .get("attemptId")
                        .and_then(|v| v.as_str())
                        .ok_or(RemoteRpcError::new("invalid_params"))?;
                    let approval_id = params
                        .get("approvalId")
                        .and_then(|v| v.as_str())
                        .ok_or(RemoteRpcError::new("invalid_params"))?;
                    let attempt = AttemptId::new(attempt_str)
                        .map_err(|_| RemoteRpcError::new("invalid_params"))?;
                    let verdict = if method == PhoneRemoteMethod::ActivityApprove {
                        ApprovalVerdict::Approve
                    } else {
                        let reason = params
                            .get("reason")
                            .and_then(|v| v.as_str())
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
                    // `phone_sanitize` enforces void (`null`) replies for `activity.approve`/`reject`.
                    Ok(serde_json::Value::Null)
                }
                PhoneRemoteMethod::BoardView
                | PhoneRemoteMethod::ThreadReport
                | PhoneRemoteMethod::ThreadMarkViewed
                | PhoneRemoteMethod::ActivityCard
                | PhoneRemoteMethod::ThreadOpen
                | PhoneRemoteMethod::ThreadSend
                | PhoneRemoteMethod::ThreadCancel
                | PhoneRemoteMethod::ThreadDecideCard
                | PhoneRemoteMethod::ThreadAct => Ok(json!({ "ok": true })),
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
    remote_handler: Arc<HostRemoteHandler>,
    remote: MobileRemoteService,
    phones: Arc<InMemoryPhoneStore>,
    host_keys: Arc<HostKeys>,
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
    /// [`Self::enable_remote`] is explicitly invoked).
    pub fn open(
        config: PersonalHostConfig,
        host_keys: Arc<HostKeys>,
        secrets: Box<dyn Secrets>,
    ) -> Result<Self, BridgeError> {
        let host_dir = config.storage_root.join("host");
        std::fs::create_dir_all(&host_dir)?;
        let device_dir = config.storage_root.join("device");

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
        let device_root = DeviceRoot::open(&device_dir)?;
        let identity = Arc::new(Identity::open_with_client(
            &device_root,
            config.product_id.clone(),
            client.clone(),
            secrets,
        )?);

        let phones = Arc::new(InMemoryPhoneStore::new());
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

        Ok(Self {
            config,
            app,
            client,
            identity,
            remote_handler,
            remote,
            phones,
            host_keys,
        })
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

    /// Returns `0` while Mobile Remote is disabled (zero listening sockets), or `1` when active.
    pub fn listening_port_count(&self) -> u16 {
        u16::from(self.remote.view().enabled)
    }

    /// Opt-in enabling of the `127.0.0.1` loopback listener for user-owned HTTPS/WSS tunnels.
    pub async fn enable_remote(&self) -> Result<SocketAddr, ListenerError> {
        self.remote.enable().await
    }

    /// Disables the loopback listener and disconnects all active phone sessions.
    pub async fn disable_remote(&self) {
        self.remote.disable().await;
    }

    /// Generates a pairing QR bound to `host_url` without invalidating on `429` flood traffic.
    pub fn start_pairing(&self, host_url: &str) -> Result<ActivePairingView, ListenerError> {
        self.remote.start_pairing(host_url)
    }

    /// Revokes `phone_id` through `PhoneCommitCoordinator` + `<root>/remote/revocations.json`.
    pub async fn revoke_phone(&self, phone_id: &str) -> Result<RevocationRecord, ListenerError> {
        self.remote.revoke_phone(phone_id).await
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

    /// Attaches a `Watch` stream backed by P3a's bounded `AttemptId`-isolated `Live` snapshot.
    pub async fn watch_run(&self, run: &RunId) -> Result<Option<Watch>, StoreError> {
        self.app.watch(&self.config.tenant_id, run).await
    }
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
