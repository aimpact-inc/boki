//! P5 Host Relay connector (`not(ios/android)`) built directly on `boki-relay`'s frozen wire
//! contract v1 and P-256 ECDSA authenticator.
//!
//! Every relay payload stays strictly opaque (pairing ciphertext or `byok_wire::direct_channel`
//! AEAD frames); the relay never holds decryption keys.
//!
//! WebSocket close code `4000` (`superseded_by_newer_host`) places the Host into
//! [`RelayConnectionState::Superseded`] standby with **zero auto-reconnect** until
//! `MobileRemoteService::resume_relay` is explicitly called.

use std::collections::HashMap;
use std::future::Future;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

pub use boki_relay::auth::{
    AuthError, VerifiedHost, host_hello_signing_bytes, sign_host_hello, verify_host_hello,
};
pub use boki_relay::wire::{
    CLOSE_CODE_HOST_OFFLINE, CLOSE_CODE_HOST_RECONNECTED, CLOSE_CODE_RECONNECTED_SAME_INSTANCE,
    CLOSE_CODE_ROOM_FULL, CLOSE_CODE_SUPERSEDED, CLOSE_CODE_UNAUTHORIZED_HOST,
    CLOSE_REASON_HOST_OFFLINE, CLOSE_REASON_HOST_RECONNECTED,
    CLOSE_REASON_RECONNECTED_SAME_INSTANCE, CLOSE_REASON_ROOM_FULL, CLOSE_REASON_SUPERSEDED,
    CLOSE_REASON_UNAUTHORIZED_HOST, FrameKind, HOST_HELLO_MAX_CLOCK_SKEW_MS, HostHello, HostReady,
    HostToRelayMessage, PushWakeProvider, PushWakeTarget, RELAY_AUTH_DOMAIN,
    RELAY_PROTOCOL_VERSION, RelayToHostMessage, decode_base64url, encode_base64url, host_ws_url,
    room_url, validate_instance_id,
};
use byok_wire::direct_channel::HostKeys;
use byok_wire::hpke::P256PrivateKey;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{Connector, connect_async, connect_async_tls_with_config};
use url::Url;
use uuid::Uuid;

use crate::client::webpki_tls_config;
use crate::listener::{
    ListenerError, SharedState, WsCountGuard, process_pair_request, run_host_session_with_io,
};
use crate::rate_limit::RateLimitResult;
use crate::scheduler::{HEARTBEAT_INTERVAL, HEARTBEAT_TIMEOUT};

const RELAY_READY_TIMEOUT: Duration = Duration::from_secs(10);
const RELAY_RECONNECT_MIN: Duration = Duration::from_millis(200);
const RELAY_RECONNECT_MAX: Duration = Duration::from_secs(5);
const RELAY_OUTBOUND_QUEUE: usize = 256;
const RELAY_PHONE_INBOUND_QUEUE: usize = 128;

/// Observable lifecycle state of the outbound Host Relay connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayConnectionState {
    Disabled,
    Connecting,
    Connected { room_url: String },
    Superseded,
    Offline { reason: String },
}

/// Configuration for connecting `MobileRemoteService` to a P5 Relay.
#[derive(Clone)]
pub struct RelayConfig {
    /// Base URL (`https://relay.example`, or `http://127.0.0.1:<port>` when `allow_loopback_relay`).
    pub relay_base_url: String,
    /// Host P-256 signing private key matching `HostKeys::identity().signing_key()`.
    pub host_sign_key: P256PrivateKey,
    /// Optional explicit instance ID (`1..=64` printable non-whitespace ASCII chars).
    pub instance_id: Option<String>,
    /// Permits `http://127.0.0.1:<port>` / `ws://127.0.0.1:<port>` relays for tests only.
    pub allow_loopback_relay: bool,
    /// Optional keyless wake registration target sent after `host_ready`.
    pub wake_target: Option<PushWakeTarget>,
    /// Encrypted-channel heartbeat interval (defaults to `20s`).
    pub heartbeat_interval: Duration,
    /// Encrypted-channel heartbeat timeout (defaults to `10s`).
    pub heartbeat_timeout: Duration,
}

impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayConfig")
            .field("relay_base_url", &self.relay_base_url)
            .field("instance_id", &self.instance_id)
            .field("allow_loopback_relay", &self.allow_loopback_relay)
            .field("has_wake_target", &self.wake_target.is_some())
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("heartbeat_timeout", &self.heartbeat_timeout)
            .finish_non_exhaustive()
    }
}

impl RelayConfig {
    pub fn new(relay_base_url: impl Into<String>, host_sign_key: P256PrivateKey) -> Self {
        Self {
            relay_base_url: relay_base_url.into(),
            host_sign_key,
            instance_id: None,
            allow_loopback_relay: false,
            wake_target: None,
            heartbeat_interval: HEARTBEAT_INTERVAL,
            heartbeat_timeout: HEARTBEAT_TIMEOUT,
        }
    }
}

/// Errors produced when validating Relay URLs or signing `HostHello` messages.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RelayError {
    #[error("invalid relay base URL: {0}")]
    InvalidUrl(String),
    #[error("host signing key does not match HostKeys identity")]
    SigningKeyMismatch,
    #[error("invalid instanceId (must be 1..=64 printable non-whitespace ASCII chars)")]
    InvalidInstanceId,
    #[error("host authentication error: {0}")]
    Auth(#[from] AuthError),
}

/// Returns `true` when `instance_id` satisfies the P5 wire contract v1 rules.
pub fn is_valid_instance_id(instance_id: &str) -> bool {
    validate_instance_id(instance_id).is_ok()
}

/// Builds and signs a byte-exact [`HostHello`] using `HostKeys` and its matching signing scalar.
pub fn build_host_hello(
    host_keys: &HostKeys,
    host_sign_key: &P256PrivateKey,
    instance_id: &str,
    timestamp_ms: u64,
) -> Result<HostHello, RelayError> {
    let identity = host_keys.identity();
    if host_sign_key.public_key() != *identity.signing_key() {
        return Err(RelayError::SigningKeyMismatch);
    }
    if !is_valid_instance_id(instance_id) {
        return Err(RelayError::InvalidInstanceId);
    }
    let raw_scalar = host_sign_key.to_bytes();
    let kem_sec1 = identity.kem_key().to_bytes();
    let hello = sign_host_hello(&raw_scalar, &kem_sec1, instance_id, timestamp_ms)?;
    Ok(hello)
}

/// Resolves a Relay base URL into `(host_ws_url, room_http_url)` via `boki_relay::wire`.
///
/// Production relays require `https://` / `wss://`. Cleartext `http://127.0.0.1:<port>` /
/// `ws://127.0.0.1:<port>` is accepted only when `allow_loopback_relay` is `true`.
pub fn relay_room_urls(
    base_url: &str,
    host_key_id: &str,
    allow_loopback_relay: bool,
) -> Result<(String, String), RelayError> {
    let trimmed = base_url.trim();
    let parsed = Url::parse(trimmed).map_err(|_| RelayError::InvalidUrl(base_url.to_owned()))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(RelayError::InvalidUrl(base_url.to_owned()));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| RelayError::InvalidUrl(base_url.to_owned()))?;
    let is_loopback = host
        .parse::<Ipv4Addr>()
        .is_ok_and(|ip| ip == Ipv4Addr::LOCALHOST);
    let http_scheme = match parsed.scheme() {
        "https" | "wss" => "https",
        "http" | "ws" if allow_loopback_relay && is_loopback && parsed.port().is_some() => "http",
        _ => return Err(RelayError::InvalidUrl(base_url.to_owned())),
    };
    let authority = match parsed.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    };
    let base_path = parsed.path().trim_end_matches('/');
    let normalized_base = format!("{http_scheme}://{authority}{base_path}");
    let room_http = room_url(&normalized_base, host_key_id)
        .map_err(|_| RelayError::InvalidUrl(base_url.to_owned()))?;
    let host_ws = host_ws_url(&normalized_base, host_key_id)
        .map_err(|_| RelayError::InvalidUrl(base_url.to_owned()))?;
    Ok((host_ws, room_http))
}

#[derive(Clone, Debug)]
pub(crate) enum RelayCmd {
    Resume,
    Stop,
}

pub(crate) struct RelayHandle {
    pub(crate) cmd_tx: mpsc::UnboundedSender<RelayCmd>,
    pub(crate) state_rx: watch::Receiver<RelayConnectionState>,
    pub(crate) task: tokio::task::JoinHandle<()>,
}

pub(crate) fn spawn_relay_supervisor(
    shared: Arc<SharedState>,
    config: RelayConfig,
) -> Result<RelayHandle, ListenerError> {
    let host_key_id = shared.host_keys.identity().id().to_string();
    let (host_ws_url, room_http_url) = relay_room_urls(
        &config.relay_base_url,
        &host_key_id,
        config.allow_loopback_relay,
    )
    .map_err(|e| ListenerError::InvalidPairing(e.to_string()))?;

    if config.host_sign_key.public_key() != *shared.host_keys.identity().signing_key() {
        return Err(ListenerError::InvalidPairing(
            RelayError::SigningKeyMismatch.to_string(),
        ));
    }
    let instance_id = config
        .instance_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    if !is_valid_instance_id(&instance_id) {
        return Err(ListenerError::InvalidPairing(
            RelayError::InvalidInstanceId.to_string(),
        ));
    }

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<RelayCmd>();
    let (state_tx, state_rx) = watch::channel(RelayConnectionState::Connecting);
    let task_state_tx = state_tx.clone();
    let task = tokio::spawn(async move {
        let mut backoff = RELAY_RECONNECT_MIN;
        loop {
            task_state_tx.send_replace(RelayConnectionState::Connecting);
            let outcome = run_single_relay_connection(
                &shared,
                &config,
                &host_ws_url,
                &room_http_url,
                &host_key_id,
                &instance_id,
                &task_state_tx,
                &mut cmd_rx,
            )
            .await;

            match outcome {
                ConnOutcome::Stopped => {
                    task_state_tx.send_replace(RelayConnectionState::Disabled);
                    break;
                }
                ConnOutcome::Superseded => {
                    task_state_tx.send_replace(RelayConnectionState::Superseded);
                    backoff = RELAY_RECONNECT_MIN;
                    // Standby with zero auto-reconnect until explicit `resume_relay()`.
                    if !wait_for_resume(&mut cmd_rx).await {
                        task_state_tx.send_replace(RelayConnectionState::Disabled);
                        break;
                    }
                }
                ConnOutcome::Unauthorized => {
                    task_state_tx.send_replace(RelayConnectionState::Offline {
                        reason: CLOSE_REASON_UNAUTHORIZED_HOST.to_owned(),
                    });
                    if !wait_for_resume(&mut cmd_rx).await {
                        task_state_tx.send_replace(RelayConnectionState::Disabled);
                        break;
                    }
                }
                ConnOutcome::Disconnected {
                    reason,
                    was_connected,
                } => {
                    if was_connected {
                        backoff = RELAY_RECONNECT_MIN;
                    }
                    task_state_tx.send_replace(RelayConnectionState::Offline { reason });
                    let sleep_for = backoff;
                    backoff = (backoff * 2).min(RELAY_RECONNECT_MAX);
                    tokio::select! {
                        cmd = cmd_rx.recv() => match cmd {
                            Some(RelayCmd::Resume) => {
                                backoff = RELAY_RECONNECT_MIN;
                            }
                            Some(RelayCmd::Stop) | None => {
                                task_state_tx.send_replace(RelayConnectionState::Disabled);
                                break;
                            }
                        },
                        _ = tokio::time::sleep(sleep_for) => {}
                    }
                }
            }
        }
    });

    Ok(RelayHandle {
        cmd_tx,
        state_rx,
        task,
    })
}

async fn wait_for_resume(cmd_rx: &mut mpsc::UnboundedReceiver<RelayCmd>) -> bool {
    matches!(cmd_rx.recv().await, Some(RelayCmd::Resume))
}

enum ConnOutcome {
    Stopped,
    Superseded,
    Unauthorized,
    Disconnected { reason: String, was_connected: bool },
}

enum RelayPhoneInbound {
    Text(String),
    Binary(Vec<u8>),
    Close,
}

struct RelayPhoneStream {
    rx: mpsc::Receiver<RelayPhoneInbound>,
}

impl crate::listener::SessionSource for RelayPhoneStream {
    fn next_msg<'a>(
        &'a mut self,
    ) -> Pin<Box<dyn Future<Output = Option<crate::listener::SessionInbound>> + Send + 'a>> {
        Box::pin(async move {
            match self.rx.recv().await {
                Some(RelayPhoneInbound::Text(t)) => Some(crate::listener::SessionInbound::Text(t)),
                Some(RelayPhoneInbound::Binary(b)) => {
                    Some(crate::listener::SessionInbound::Binary(b))
                }
                Some(RelayPhoneInbound::Close) | None => None,
            }
        })
    }
}

struct RelayPhoneSink {
    conn_id: String,
    outbound_tx: mpsc::Sender<String>,
    phones: Arc<Mutex<HashMap<String, mpsc::Sender<RelayPhoneInbound>>>>,
    closed: bool,
}

impl Drop for RelayPhoneSink {
    fn drop(&mut self) {
        self.phones.lock().remove(&self.conn_id);
    }
}

impl crate::listener::SessionSink for RelayPhoneSink {
    fn send_text<'a>(
        &'a mut self,
        text: String,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            if self.closed {
                return false;
            }
            let msg = HostToRelayMessage::Frame {
                conn_id: self.conn_id.clone(),
                kind: FrameKind::Text,
                data: text,
            };
            let Ok(encoded) = serde_json::to_string(&msg) else {
                return false;
            };
            self.outbound_tx.send(encoded).await.is_ok()
        })
    }

    fn send_binary<'a>(
        &'a mut self,
        bytes: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            if self.closed {
                return false;
            }
            let msg = HostToRelayMessage::Frame {
                conn_id: self.conn_id.clone(),
                kind: FrameKind::Binary,
                data: encode_base64url(&bytes),
            };
            let Ok(encoded) = serde_json::to_string(&msg) else {
                return false;
            };
            self.outbound_tx.send(encoded).await.is_ok()
        })
    }

    fn close<'a>(
        &'a mut self,
        code: u16,
        reason: &'static str,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if self.closed {
                return;
            }
            self.closed = true;
            self.phones.lock().remove(&self.conn_id);
            let msg = HostToRelayMessage::PhoneClose {
                conn_id: self.conn_id.clone(),
                code,
                reason: reason.to_owned(),
            };
            if let Ok(encoded) = serde_json::to_string(&msg) {
                let _ = self.outbound_tx.send(encoded).await;
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_single_relay_connection(
    shared: &Arc<SharedState>,
    config: &RelayConfig,
    host_ws_url: &str,
    room_http_url: &str,
    host_key_id: &str,
    instance_id: &str,
    state_tx: &watch::Sender<RelayConnectionState>,
    cmd_rx: &mut mpsc::UnboundedReceiver<RelayCmd>,
) -> ConnOutcome {
    let connect_result = if host_ws_url.starts_with("wss://") {
        let tls = match webpki_tls_config(host_ws_url) {
            Ok(cfg) => cfg,
            Err(err) => {
                return ConnOutcome::Disconnected {
                    reason: err.to_string(),
                    was_connected: false,
                };
            }
        };
        connect_async_tls_with_config(host_ws_url, None, false, Some(Connector::Rustls(tls))).await
    } else {
        connect_async(host_ws_url).await
    };

    let (ws, _resp) = match connect_result {
        Ok(pair) => pair,
        Err(err) => {
            return ConnOutcome::Disconnected {
                reason: err.to_string(),
                was_connected: false,
            };
        }
    };
    let (mut ws_sink, mut ws_stream) = ws.split();

    let hello = match build_host_hello(
        &shared.host_keys,
        &config.host_sign_key,
        instance_id,
        (shared.config.now)(),
    ) {
        Ok(h) => h,
        Err(err) => {
            return ConnOutcome::Disconnected {
                reason: err.to_string(),
                was_connected: false,
            };
        }
    };
    let Ok(hello_json) = serde_json::to_string(&hello) else {
        return ConnOutcome::Disconnected {
            reason: "host_hello_serialize_failed".to_owned(),
            was_connected: false,
        };
    };
    if let Err(err) = ws_sink.send(WsMessage::Text(hello_json.into())).await {
        return ConnOutcome::Disconnected {
            reason: err.to_string(),
            was_connected: false,
        };
    }

    // Await `host_ready` within `10s`.
    let ready_msg = tokio::select! {
        cmd = cmd_rx.recv() => match cmd {
            Some(RelayCmd::Stop) | None => {
                let _ = ws_sink.close().await;
                return ConnOutcome::Stopped;
            }
            Some(RelayCmd::Resume) => {
                let _ = ws_sink.close().await;
                return ConnOutcome::Disconnected {
                    reason: "resume_requested".to_owned(),
                    was_connected: false,
                };
            }
        },
        res = tokio::time::timeout(RELAY_READY_TIMEOUT, ws_stream.next()) => res,
    };

    match ready_msg {
        Ok(Some(Ok(WsMessage::Text(text)))) => {
            let Ok(ready) = serde_json::from_str::<HostReady>(text.as_str()) else {
                return ConnOutcome::Disconnected {
                    reason: "invalid_host_ready".to_owned(),
                    was_connected: false,
                };
            };
            if ready.version != RELAY_PROTOCOL_VERSION || ready.host_key_id != host_key_id {
                return ConnOutcome::Disconnected {
                    reason: "invalid_host_ready".to_owned(),
                    was_connected: false,
                };
            }
        }
        Ok(Some(Ok(WsMessage::Close(frame)))) => {
            return classify_close_frame(frame.as_ref(), false);
        }
        Ok(Some(Err(err))) => {
            return ConnOutcome::Disconnected {
                reason: err.to_string(),
                was_connected: false,
            };
        }
        Ok(None) => {
            return ConnOutcome::Disconnected {
                reason: "closed_before_ready".to_owned(),
                was_connected: false,
            };
        }
        Err(_) => {
            return ConnOutcome::Disconnected {
                reason: "host_ready_timeout".to_owned(),
                was_connected: false,
            };
        }
        Ok(Some(Ok(_))) => {
            return ConnOutcome::Disconnected {
                reason: "unexpected_pre_ready_frame".to_owned(),
                was_connected: false,
            };
        }
    }

    if let Some(target) = &config.wake_target {
        let wake_msg = HostToRelayMessage::WakeRegister {
            target: Some(target.clone()),
        };
        if let Ok(encoded) = serde_json::to_string(&wake_msg) {
            let _ = ws_sink.send(WsMessage::Text(encoded.into())).await;
        }
    }

    state_tx.send_replace(RelayConnectionState::Connected {
        room_url: room_http_url.to_owned(),
    });

    let (outbound_tx, mut outbound_rx) = mpsc::channel::<String>(RELAY_OUTBOUND_QUEUE);
    let phones: Arc<Mutex<HashMap<String, mpsc::Sender<RelayPhoneInbound>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let (relay_shutdown_tx, relay_shutdown_rx) = watch::channel(false);

    let mut ping_interval = tokio::time::interval(HEARTBEAT_INTERVAL);
    ping_interval.tick().await;

    let outcome = loop {
        tokio::select! {
            biased;
            cmd = cmd_rx.recv() => match cmd {
                Some(RelayCmd::Stop) | None => {
                    let _ = relay_shutdown_tx.send(true);
                    let _ = ws_sink.close().await;
                    break ConnOutcome::Stopped;
                }
                Some(RelayCmd::Resume) => {}
            },
            Some(outbound) = outbound_rx.recv() => {
                if let Err(err) = ws_sink.send(WsMessage::Text(outbound.into())).await {
                    break ConnOutcome::Disconnected {
                        reason: err.to_string(),
                        was_connected: true,
                    };
                }
            }
            _ = ping_interval.tick() => {
                let ping = HostToRelayMessage::Ping { ts: (shared.config.now)() };
                if let Ok(encoded) = serde_json::to_string(&ping)
                    && let Err(err) = ws_sink.send(WsMessage::Text(encoded.into())).await
                {
                    break ConnOutcome::Disconnected {
                        reason: err.to_string(),
                        was_connected: true,
                    };
                }
            }
            incoming = ws_stream.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(text))) => {
                        let Ok(msg) = serde_json::from_str::<RelayToHostMessage>(text.as_str()) else {
                            continue;
                        };
                        handle_relay_message(
                            msg,
                            shared,
                            config,
                            &outbound_tx,
                            &phones,
                            &relay_shutdown_rx,
                        )
                        .await;
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        let _ = ws_sink.send(WsMessage::Pong(p)).await;
                    }
                    Some(Ok(WsMessage::Pong(_))) | Some(Ok(WsMessage::Binary(_))) => {}
                    Some(Ok(WsMessage::Close(frame))) => {
                        break classify_close_frame(frame.as_ref(), true);
                    }
                    Some(Ok(WsMessage::Frame(_))) => {}
                    Some(Err(err)) => {
                        break ConnOutcome::Disconnected {
                            reason: err.to_string(),
                            was_connected: true,
                        };
                    }
                    None => {
                        break ConnOutcome::Disconnected {
                            reason: "relay_eof".to_owned(),
                            was_connected: true,
                        };
                    }
                }
            }
        }
    };

    let _ = relay_shutdown_tx.send(true);
    let drained: Vec<_> = phones.lock().drain().map(|(_, tx)| tx).collect();
    for tx in drained {
        let _ = tx.try_send(RelayPhoneInbound::Close);
    }
    outcome
}

fn classify_close_frame(
    frame: Option<&tokio_tungstenite::tungstenite::protocol::CloseFrame>,
    was_connected: bool,
) -> ConnOutcome {
    let Some(frame) = frame else {
        return ConnOutcome::Disconnected {
            reason: "relay_closed".to_owned(),
            was_connected,
        };
    };
    let code: u16 = frame.code.into();
    match code {
        CLOSE_CODE_SUPERSEDED => ConnOutcome::Superseded,
        CLOSE_CODE_UNAUTHORIZED_HOST => ConnOutcome::Unauthorized,
        _ => ConnOutcome::Disconnected {
            reason: if frame.reason.is_empty() {
                format!("close_{code}")
            } else {
                frame.reason.to_string()
            },
            was_connected,
        },
    }
}

async fn handle_relay_message(
    msg: RelayToHostMessage,
    shared: &Arc<SharedState>,
    config: &RelayConfig,
    outbound_tx: &mpsc::Sender<String>,
    phones: &Arc<Mutex<HashMap<String, mpsc::Sender<RelayPhoneInbound>>>>,
    shutdown_rx: &watch::Receiver<bool>,
) {
    match msg {
        RelayToHostMessage::Ping { ts } => {
            let pong = HostToRelayMessage::Pong { ts };
            if let Ok(encoded) = serde_json::to_string(&pong) {
                let _ = outbound_tx.send(encoded).await;
            }
        }
        RelayToHostMessage::Pong { .. }
        | RelayToHostMessage::WakeAck { .. }
        | RelayToHostMessage::HostReady { .. } => {}
        RelayToHostMessage::PairRequest { req_id, body } => {
            let (status, retry_after_secs, resp_body) =
                if body.len() > shared.config.max_pair_body_bytes {
                    (413, None, r#"{"error":"payload_too_large"}"#.to_owned())
                } else {
                    process_pair_request(shared, &body)
                };
            let reply = HostToRelayMessage::PairResponse {
                req_id,
                status,
                retry_after_secs,
                body: resp_body,
            };
            if let Ok(encoded) = serde_json::to_string(&reply) {
                let _ = outbound_tx.send(encoded).await;
            }
        }
        RelayToHostMessage::PhoneOpen { conn_id } => {
            if conn_id.is_empty() || conn_id.len() > 128 {
                return;
            }
            if let RateLimitResult::Limited { .. } = shared.limiters.consume_handshake_upgrade() {
                send_phone_close(outbound_tx, &conn_id, 4429, "rate_limit_exceeded").await;
                return;
            }
            let Some(count_guard) = WsCountGuard::try_acquire(shared) else {
                send_phone_close(outbound_tx, &conn_id, 4429, "rate_limit_exceeded").await;
                return;
            };

            let (in_tx, in_rx) = mpsc::channel::<RelayPhoneInbound>(RELAY_PHONE_INBOUND_QUEUE);
            if let Some(prev) = phones.lock().insert(conn_id.clone(), in_tx) {
                let _ = prev.try_send(RelayPhoneInbound::Close);
            }

            let session_sink = RelayPhoneSink {
                conn_id,
                outbound_tx: outbound_tx.clone(),
                phones: Arc::clone(phones),
                closed: false,
            };
            let session_source = RelayPhoneStream { rx: in_rx };
            let session_shared = Arc::clone(shared);
            let session_shutdown = shutdown_rx.clone();
            let hb_interval = config.heartbeat_interval;
            let hb_timeout = config.heartbeat_timeout;

            tokio::spawn(async move {
                run_host_session_with_io(
                    session_sink,
                    session_source,
                    session_shared,
                    count_guard,
                    session_shutdown,
                    hb_interval,
                    hb_timeout,
                )
                .await;
            });
        }
        RelayToHostMessage::Frame {
            conn_id,
            kind,
            data,
        } => {
            let inbound = match kind {
                FrameKind::Text => RelayPhoneInbound::Text(data),
                FrameKind::Binary => match decode_base64url(&data) {
                    Ok(bytes) => RelayPhoneInbound::Binary(bytes),
                    Err(_) => {
                        if let Some(tx) = phones.lock().remove(&conn_id) {
                            let _ = tx.try_send(RelayPhoneInbound::Close);
                        }
                        send_phone_close(outbound_tx, &conn_id, 1002, "invalid_base64").await;
                        return;
                    }
                },
            };
            let tx_opt = phones.lock().get(&conn_id).cloned();
            if let Some(tx) = tx_opt
                && tx.send(inbound).await.is_err()
            {
                phones.lock().remove(&conn_id);
            }
        }
        RelayToHostMessage::PhoneClose { conn_id, .. } => {
            if let Some(tx) = phones.lock().remove(&conn_id) {
                let _ = tx.try_send(RelayPhoneInbound::Close);
            }
        }
    }
}

async fn send_phone_close(
    outbound_tx: &mpsc::Sender<String>,
    conn_id: &str,
    code: u16,
    reason: &str,
) {
    let msg = HostToRelayMessage::PhoneClose {
        conn_id: conn_id.to_owned(),
        code,
        reason: reason.to_owned(),
    };
    if let Ok(encoded) = serde_json::to_string(&msg) {
        let _ = outbound_tx.send(encoded).await;
    }
}
