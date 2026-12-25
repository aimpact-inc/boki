//! Encrypted phone-side client speaking `byok_wire::direct_channel::PhoneSession` over a
//! user-owned HTTPS/WSS tunnel (or explicit loopback `127.0.0.1` endpoint for tests).
//!
//! Provenance (TypeScript `byok-sdk`):
//! - `docs/adr/ADR-0079-mobile-remote-control.md` D1, D3, D4, D6, D7.
//!
//! Invariants protected:
//! - Production [`RemoteEndpoint::Wss`] requires `wss://` with publicly trusted webpki TLS roots;
//!   never downgrades to cleartext `ws://`.
//! - Pairing persists/returns [`PairedHost`] ONLY after verifying the Host-authenticated,
//!   transcript-bound post-commit confirmation via `PendingPairing::finish`.
//! - An unauthenticated HTTP `401`/`403` from a tunnel/proxy is NEVER treated as revocation; only a
//!   Host-authenticated `RevocationNotice` returns [`ClientError::Revoked`].

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use byok_wire::direct_channel::{
    PairedHost, PendingPairing, PhoneKeys, PhoneSession, QrPayload, ServerAnswer,
};
use byok_wire::hpke::P256PrivateKey;
use futures_util::{SinkExt, StreamExt};
use rustls::ClientConfig;
use rustls_pki_types::ServerName;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async, connect_async_tls_with_config,
};
use url::Url;
use zeroize::Zeroizing;

use crate::contract::{MOBILE_REMOTE_PAIR_PATH, MOBILE_REMOTE_WS_PATH};
use crate::framing::{DEFAULT_MAX_HEAD_BYTES, DEFAULT_MAX_PAIR_BODY_BYTES, read_bounded_body};
use crate::lan_direct::{DirectRoute, RouteKind, parse_routes_frame};
use crate::rng::OsRng;
use crate::scheduler::{
    ChunkReassembler, DualPriorityScheduler, HEARTBEAT_INTERVAL, HEARTBEAT_TIMEOUT,
    HeartbeatTracker, Reassembled, make_pong_frame, parse_ping_frame, parse_pong_frame,
};

/// Target endpoint for a paired Host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteEndpoint {
    /// User-owned HTTPS/WSS tunnel (`wss://...` only; publicly trusted webpki TLS roots).
    Wss(Url),
    /// Explicit loopback `127.0.0.1` endpoint behind a local tunnel terminator or integration test.
    LoopbackWs { port: u16 },
    /// Explicit loopback Relay room (`http://127.0.0.1:<port>/relay/v1/room/<host_key_id>`) for tests.
    LoopbackRelay { port: u16, room_path: String },
}

impl RemoteEndpoint {
    /// Parses a `wss://` URL (or converts `https://` to `wss://`), rejecting cleartext schemes.
    pub fn from_wss_url(raw: &str) -> Result<Self, ClientError> {
        let mut parsed =
            Url::parse(raw).map_err(|_| ClientError::InvalidEndpoint(raw.to_owned()))?;
        match parsed.scheme() {
            "wss" => {}
            "https" => {
                parsed
                    .set_scheme("wss")
                    .map_err(|()| ClientError::InvalidEndpoint(raw.to_owned()))?;
            }
            _ => return Err(ClientError::InvalidEndpoint(raw.to_owned())),
        }
        if parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(ClientError::InvalidEndpoint(raw.to_owned()));
        }
        Ok(Self::Wss(parsed))
    }

    pub fn ws_url(&self) -> String {
        match self {
            Self::Wss(url) => {
                let base = url.as_str().trim_end_matches('/');
                format!("{base}{MOBILE_REMOTE_WS_PATH}")
            }
            Self::LoopbackWs { port } => format!("ws://127.0.0.1:{port}{MOBILE_REMOTE_WS_PATH}"),
            Self::LoopbackRelay { port, room_path } => {
                format!("ws://127.0.0.1:{port}{room_path}{MOBILE_REMOTE_WS_PATH}")
            }
        }
    }

    fn pair_target(&self) -> PairTarget {
        match self {
            Self::Wss(url) => {
                let host = url.host_str().unwrap_or_default().to_owned();
                let port = url.port().unwrap_or(443);
                let base_path = url.path().trim_end_matches('/');
                PairTarget::Https {
                    host,
                    port,
                    path: format!("{base_path}{MOBILE_REMOTE_PAIR_PATH}"),
                }
            }
            Self::LoopbackWs { port } => PairTarget::LoopbackHttp {
                port: *port,
                path: MOBILE_REMOTE_PAIR_PATH.to_owned(),
            },
            Self::LoopbackRelay { port, room_path } => PairTarget::LoopbackHttp {
                port: *port,
                path: format!("{room_path}{MOBILE_REMOTE_PAIR_PATH}"),
            },
        }
    }
}

enum PairTarget {
    Https {
        host: String,
        port: u16,
        path: String,
    },
    LoopbackHttp {
        port: u16,
        path: String,
    },
}

/// Errors produced by pairing or encrypted WebSocket RPC calls.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("Invalid remote endpoint (must be wss:// or https:// without credentials/query): {0}")]
    InvalidEndpoint(String),
    #[error("Endpoint origin {actual} does not match pinned Host origin {expected}")]
    OriginMismatch { expected: String, actual: String },
    #[error("Stored mobile pairing data is corrupted: {0}")]
    StorageCorrupted(String),
    #[error("Direct-channel protocol error: {0}")]
    Protocol(#[from] byok_wire::direct_channel::Error),
    #[error("Pairing rejected with HTTP status {status}")]
    PairingHttpStatus { status: u16 },
    #[error("Phone pairing was revoked by the Host at {revoked_at_ms}")]
    Revoked { revoked_at_ms: u64 },
    #[error("WebSocket transport error: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("Invalid JSON frame from Host: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Host connection closed")]
    Closed,
    #[error("Unexpected message from Host during handshake or RPC")]
    UnexpectedMessage,
}

/// Inbound message surfaced on a live [`PhoneClient`].
#[derive(Clone, Debug, PartialEq)]
pub enum PhoneInbound {
    /// Sanitized Host event pushed over the encrypted channel.
    Event(Value),
    /// Host-authenticated revocation notice (caller may delete stored pairing).
    Revoked { revoked_at_ms: u64 },
    /// Transport closed cleanly or dropped without an authenticated revocation notice.
    Closed,
}

/// Performs full QR pairing over HTTP(S) `POST /remote/v1/pair`.
///
/// Returns [`PairedHost`] ONLY after `PendingPairing::finish` verifies the Host-authenticated,
/// transcript-bound post-commit confirmation.
pub async fn pair_with_host(
    endpoint: &RemoteEndpoint,
    qr: &QrPayload,
    phone_keys: &PhoneKeys,
    phone_label: &str,
    now_ms: u64,
) -> Result<PairedHost, ClientError> {
    let mut rng = OsRng;
    let (request_json, mut pending) =
        PendingPairing::start(qr, phone_keys, phone_label, now_ms, &mut rng)?;
    let (status, body) = post_json(&endpoint.pair_target(), &request_json).await?;
    if status != 200 {
        return Err(ClientError::PairingHttpStatus { status });
    }
    let confirmation = String::from_utf8(body).map_err(|_| ClientError::UnexpectedMessage)?;
    let paired = pending.finish(&confirmation)?;
    Ok(paired)
}

/// Authenticated encrypted WebSocket RPC + event stream client backed by [`PhoneSession`].
pub struct PhoneClient {
    sink: futures_util::stream::SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, WsMessage>,
    stream: futures_util::stream::SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>,
    session: PhoneSession,
    reassembler: ChunkReassembler,
    next_id: u64,
    pending_events: VecDeque<PhoneInbound>,
}

impl std::fmt::Debug for PhoneClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhoneClient")
            .field("active", &self.session.is_active())
            .field("next_id", &self.next_id)
            .field("buffered_events", &self.pending_events.len())
            .finish()
    }
}

impl PhoneClient {
    /// Connects to `endpoint`, completes the mutually authenticated `byok_wire::direct_channel`
    /// handshake (`ServerChallenge` -> `ClientHello` -> `ServerHello` -> `ClientConfirm` ->
    /// `ServerActivate`), and returns an active client.
    pub async fn connect(
        endpoint: &RemoteEndpoint,
        paired_host: &PairedHost,
        phone_keys: Arc<PhoneKeys>,
        include_signing_key: bool,
    ) -> Result<Self, ClientError> {
        let ws_url = endpoint.ws_url();
        let use_tls = matches!(endpoint, RemoteEndpoint::Wss(_));
        Self::connect_ws_url(
            &ws_url,
            use_tls,
            paired_host,
            phone_keys,
            include_signing_key,
        )
        .await
    }

    pub(crate) async fn connect_ws_url(
        ws_url: &str,
        use_tls: bool,
        paired_host: &PairedHost,
        phone_keys: Arc<PhoneKeys>,
        include_signing_key: bool,
    ) -> Result<Self, ClientError> {
        let mut session = PhoneSession::new(paired_host, phone_keys)?;
        let (ws, _resp) = if use_tls {
            let connector = Connector::Rustls(webpki_tls_config(ws_url)?);
            connect_async_tls_with_config(ws_url, None, false, Some(connector)).await?
        } else {
            connect_async(ws_url).await?
        };
        let (mut sink, mut stream) = ws.split();

        let challenge_text = match stream.next().await {
            Some(Ok(WsMessage::Text(t))) => t.to_string(),
            Some(Ok(_)) => return Err(ClientError::UnexpectedMessage),
            Some(Err(e)) => return Err(ClientError::WebSocket(e)),
            None => return Err(ClientError::Closed),
        };

        let mut rng = OsRng;
        let hello = session.receive_challenge(&challenge_text, include_signing_key, &mut rng)?;
        sink.send(WsMessage::Text(hello.into())).await?;

        let answer_text = match stream.next().await {
            Some(Ok(WsMessage::Text(t))) => t.to_string(),
            Some(Ok(_)) => return Err(ClientError::UnexpectedMessage),
            Some(Err(e)) => return Err(ClientError::WebSocket(e)),
            None => return Err(ClientError::Closed),
        };

        let confirm = match session.receive_answer(&answer_text)? {
            ServerAnswer::Confirm(msg) => msg,
            ServerAnswer::Revoked { revoked_at_ms } => {
                session.close();
                return Err(ClientError::Revoked { revoked_at_ms });
            }
        };
        sink.send(WsMessage::Text(confirm.into())).await?;

        let activation_text = match stream.next().await {
            Some(Ok(WsMessage::Text(t))) => t.to_string(),
            Some(Ok(_)) => return Err(ClientError::UnexpectedMessage),
            Some(Err(e)) => return Err(ClientError::WebSocket(e)),
            None => return Err(ClientError::Closed),
        };
        // Could be either `ServerActivate` or a signed `RevocationNotice` issued at the fence.
        if session.receive_activation(&activation_text).is_err() {
            let revoked_at_ms = session.receive_revocation(&activation_text)?;
            session.close();
            return Err(ClientError::Revoked { revoked_at_ms });
        }

        Ok(Self {
            sink,
            stream,
            session,
            reassembler: ChunkReassembler::default(),
            next_id: 1,
            pending_events: VecDeque::new(),
        })
    }

    pub fn is_active(&self) -> bool {
        self.session.is_active()
    }

    /// Sends one encrypted RPC request and awaits its matching `rpc_result` frame.
    ///
    /// Push events arriving meanwhile are buffered for [`Self::next_inbound`]. A signed
    /// `RevocationNotice` arriving mid-flight wipes session keys and returns
    /// [`ClientError::Revoked`].
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let req = json!({
            "kind": "rpc",
            "id": id,
            "method": method,
            "params": params,
        });
        let plaintext = serde_json::to_vec(&req)?;
        let sealed = self.session.seal_frame(&plaintext)?;
        self.sink.send(WsMessage::Binary(sealed.into())).await?;

        loop {
            match self.stream.next().await {
                Some(Ok(WsMessage::Binary(data))) => {
                    let pt = self.session.open_frame(&data)?;
                    let value = match self
                        .reassembler
                        .feed_bytes(&pt)
                        .map_err(|_| ClientError::UnexpectedMessage)?
                    {
                        Reassembled::Pending => continue,
                        Reassembled::Complete(v) => v,
                    };
                    if let Some(ts) = parse_ping_frame(&value) {
                        let pong = serde_json::to_vec(&make_pong_frame(ts))?;
                        let sealed = self.session.seal_frame(&pong)?;
                        self.sink.send(WsMessage::Binary(sealed.into())).await?;
                        continue;
                    }
                    if parse_pong_frame(&value).is_some() || parse_routes_frame(&value).is_some() {
                        continue;
                    }
                    match value.get("kind").and_then(Value::as_str) {
                        Some("rpc_result")
                            if value.get("id").and_then(Value::as_u64) == Some(id) =>
                        {
                            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                        }
                        Some("event") => {
                            let event = value.get("event").cloned().unwrap_or(Value::Null);
                            self.pending_events.push_back(PhoneInbound::Event(event));
                        }
                        _ => return Err(ClientError::UnexpectedMessage),
                    }
                }
                Some(Ok(WsMessage::Text(text))) => {
                    let revoked_at_ms = self.session.receive_revocation(text.as_str())?;
                    self.session.close();
                    return Err(ClientError::Revoked { revoked_at_ms });
                }
                Some(Ok(WsMessage::Ping(p))) => {
                    let _ = self.sink.send(WsMessage::Pong(p)).await;
                }
                Some(Ok(WsMessage::Pong(_))) => {}
                Some(Ok(WsMessage::Close(_))) | None => {
                    self.session.close();
                    return Err(ClientError::Closed);
                }
                Some(Ok(WsMessage::Frame(_))) => return Err(ClientError::UnexpectedMessage),
                Some(Err(e)) => {
                    self.session.close();
                    return Err(ClientError::WebSocket(e));
                }
            }
        }
    }

    /// Reads the next buffered or live pushed event or signed revocation notice.
    pub async fn next_inbound(&mut self) -> Result<PhoneInbound, ClientError> {
        if let Some(buffered) = self.pending_events.pop_front() {
            return Ok(buffered);
        }
        loop {
            match self.stream.next().await {
                Some(Ok(WsMessage::Binary(data))) => {
                    let pt = self.session.open_frame(&data)?;
                    let value = match self
                        .reassembler
                        .feed_bytes(&pt)
                        .map_err(|_| ClientError::UnexpectedMessage)?
                    {
                        Reassembled::Pending => continue,
                        Reassembled::Complete(v) => v,
                    };
                    if let Some(ts) = parse_ping_frame(&value) {
                        let pong = serde_json::to_vec(&make_pong_frame(ts))?;
                        let sealed = self.session.seal_frame(&pong)?;
                        self.sink.send(WsMessage::Binary(sealed.into())).await?;
                        continue;
                    }
                    if parse_pong_frame(&value).is_some() || parse_routes_frame(&value).is_some() {
                        continue;
                    }
                    if value.get("kind").and_then(Value::as_str) == Some("event") {
                        return Ok(PhoneInbound::Event(
                            value.get("event").cloned().unwrap_or(Value::Null),
                        ));
                    }
                    return Err(ClientError::UnexpectedMessage);
                }
                Some(Ok(WsMessage::Text(text))) => {
                    let revoked_at_ms = self.session.receive_revocation(text.as_str())?;
                    self.session.close();
                    return Ok(PhoneInbound::Revoked { revoked_at_ms });
                }
                Some(Ok(WsMessage::Ping(p))) => {
                    let _ = self.sink.send(WsMessage::Pong(p)).await;
                }
                Some(Ok(WsMessage::Pong(_))) => {}
                Some(Ok(WsMessage::Close(_))) | None => {
                    self.session.close();
                    return Ok(PhoneInbound::Closed);
                }
                Some(Ok(WsMessage::Frame(_))) => return Err(ClientError::UnexpectedMessage),
                Some(Err(e)) => {
                    self.session.close();
                    return Err(ClientError::WebSocket(e));
                }
            }
        }
    }

    /// Wipes session keys and closes the WebSocket transport.
    pub async fn close(mut self) {
        self.session.close();
        let _ = self.sink.close().await;
    }
}

/// Generates a fresh P-256 phone signing key and its derived [`PhoneKeys`].
pub fn generate_phone_keypair() -> (P256PrivateKey, Arc<PhoneKeys>) {
    let mut rng = OsRng;
    let signing = P256PrivateKey::generate(&mut rng);
    let keys = Arc::new(PhoneKeys::new(signing.clone()));
    (signing, keys)
}

/// Canonicalizes an `https://` or `wss://` endpoint URL for exact paired-origin equality checks.
fn canonical_https_url(raw: &str) -> Result<String, ClientError> {
    let parsed = Url::parse(raw).map_err(|_| ClientError::InvalidEndpoint(raw.to_owned()))?;
    if !matches!(parsed.scheme(), "https" | "wss")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ClientError::InvalidEndpoint(raw.to_owned()));
    }
    let host = parsed.host_str().unwrap_or_default();
    let authority = match parsed.port() {
        Some(port) if port != 443 => format!("{host}:{port}"),
        _ => host.to_owned(),
    };
    let path = parsed.path().trim_end_matches('/');
    Ok(format!("https://{authority}{path}"))
}

fn parse_loopback_override(raw: &str, expected_host_key_id: &str) -> Option<RemoteEndpoint> {
    let parsed = Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "ws")
        || parsed.host_str()? != "127.0.0.1"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let port = parsed.port().filter(|p| *p > 0)?;
    let path = parsed.path().trim_end_matches('/');
    if path.is_empty() {
        return Some(RemoteEndpoint::LoopbackWs { port });
    }
    let expected_room = format!("/relay/v1/room/{expected_host_key_id}");
    if path == expected_room {
        return Some(RemoteEndpoint::LoopbackRelay {
            port,
            room_path: expected_room,
        });
    }
    None
}

fn resolve_endpoint_against_pinned(
    tunnel_input: Option<&str>,
    pinned_host_url: &str,
    pinned_host_key_id: &str,
    allow_loopback_override: bool,
) -> Result<RemoteEndpoint, ClientError> {
    let trimmed = tunnel_input.map(str::trim).filter(|s| !s.is_empty());
    let Some(raw) = trimmed else {
        return RemoteEndpoint::from_wss_url(pinned_host_url);
    };
    if let Some(loopback) = parse_loopback_override(raw, pinned_host_key_id) {
        if allow_loopback_override {
            return Ok(loopback);
        }
        return Err(ClientError::InvalidEndpoint(raw.to_owned()));
    }
    let actual = canonical_https_url(raw)?;
    let expected = canonical_https_url(pinned_host_url)?;
    if actual != expected {
        return Err(ClientError::OriginMismatch { expected, actual });
    }
    RemoteEndpoint::from_wss_url(&actual)
}

/// Validates a user-entered tunnel URL against the pinned [`QrPayload`] origin before pairing.
///
/// Empty input uses `qr.host_url()`. A literal `http://127.0.0.1:<port>` / `ws://127.0.0.1:<port>`
/// or matching `http://127.0.0.1:<port>/relay/v1/room/<host_key_id>` override is accepted only when
/// `allow_loopback_override` is `true` (debug / test builds).
pub fn resolve_pairing_endpoint(
    tunnel_input: &str,
    qr: &QrPayload,
    allow_loopback_override: bool,
) -> Result<RemoteEndpoint, ClientError> {
    let host_key_id = qr.host().id().to_string();
    resolve_endpoint_against_pinned(
        Some(tunnel_input),
        qr.host_url(),
        &host_key_id,
        allow_loopback_override,
    )
}

/// Validates an optional transport override against an already paired [`PairedHost`] origin.
pub fn resolve_paired_endpoint(
    tunnel_override: Option<&str>,
    paired: &PairedHost,
    allow_loopback_override: bool,
) -> Result<RemoteEndpoint, ClientError> {
    let host_key_id = paired.host().id().to_string();
    resolve_endpoint_against_pinned(
        tunnel_override,
        paired.host_url(),
        &host_key_id,
        allow_loopback_override,
    )
}

/// Persisted mobile pairing record containing the phone's P-256 signing scalar, pinned host
/// metadata, and optional debug loopback endpoint override.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredPhonePairing {
    phone_signing_key_b64: String,
    paired_host: PairedHost,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    loopback_override: Option<String>,
}

impl std::fmt::Debug for StoredPhonePairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredPhonePairing")
            .field("host_url", &self.paired_host.host_url())
            .field("phone_id", &self.paired_host.phone_id())
            .field("loopback_override", &self.loopback_override.is_some())
            .finish_non_exhaustive()
    }
}

impl StoredPhonePairing {
    /// Builds a serializable pairing record from the phone signing key and verified [`PairedHost`].
    pub fn new(
        signing_key: &P256PrivateKey,
        paired_host: PairedHost,
        loopback_override: Option<String>,
    ) -> Self {
        let raw_key = signing_key.to_bytes();
        let phone_signing_key_b64 = STANDARD.encode(raw_key.as_slice());
        Self {
            phone_signing_key_b64,
            paired_host,
            loopback_override,
        }
    }

    /// Serializes the pairing record into a zeroizing JSON string for local app storage.
    pub fn to_json_zeroizing(&self) -> Result<Zeroizing<String>, ClientError> {
        let json = serde_json::to_string(self)?;
        Ok(Zeroizing::new(json))
    }

    /// Parses and validates a stored pairing record, ensuring the signing key matches `paired_host`.
    pub fn from_json(
        raw: &str,
    ) -> Result<(Arc<PhoneKeys>, PairedHost, Option<String>), ClientError> {
        let parsed: Self =
            serde_json::from_str(raw).map_err(|e| ClientError::StorageCorrupted(e.to_string()))?;
        let decoded = Zeroizing::new(
            STANDARD
                .decode(parsed.phone_signing_key_b64.as_bytes())
                .map_err(|e| ClientError::StorageCorrupted(e.to_string()))?,
        );
        let key_bytes: [u8; 32] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| ClientError::StorageCorrupted("invalid signing key length".to_owned()))?;
        let key_bytes = Zeroizing::new(key_bytes);
        let signing = P256PrivateKey::from_bytes(&key_bytes)
            .map_err(|e| ClientError::StorageCorrupted(e.to_string()))?;
        let keys = Arc::new(PhoneKeys::new(signing));
        if keys.id() != parsed.paired_host.phone_id() {
            return Err(ClientError::StorageCorrupted(
                "signing key does not match paired host phone_id".to_owned(),
            ));
        }
        Ok((keys, parsed.paired_host, parsed.loopback_override))
    }
}

/// Active encrypted transport currently carrying phone RPC traffic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveTransportRoute {
    TunnelOrRelay,
    LanDirect(SocketAddr),
    TailnetDirect(SocketAddr),
}

/// Optional tuning knobs for [`connect_managed_with_options`].
#[derive(Clone, Debug)]
pub struct PhoneConnectionOptions {
    pub heartbeat_interval: std::time::Duration,
    pub heartbeat_timeout: std::time::Duration,
    pub direct_probe_timeout: std::time::Duration,
    pub enable_direct_upgrade: bool,
    pub allow_loopback_direct: bool,
}

impl Default for PhoneConnectionOptions {
    fn default() -> Self {
        Self {
            heartbeat_interval: HEARTBEAT_INTERVAL,
            heartbeat_timeout: HEARTBEAT_TIMEOUT,
            direct_probe_timeout: std::time::Duration::from_secs(2),
            enable_direct_upgrade: true,
            allow_loopback_direct: false,
        }
    }
}

enum ActorCommand {
    Call {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value, ClientError>>,
    },
    Close,
}

/// Deadlock-free concurrent handle to a live [`PhoneSession`] actor loop with `8 KiB`
/// dual-priority framing, `20s` heartbeat, and opt-in `LAN / Tailnet Direct` hot-swap + fallback.
#[derive(Clone, Debug)]
pub struct PhoneConnection {
    tx: mpsc::UnboundedSender<ActorCommand>,
    route_rx: watch::Receiver<ActiveTransportRoute>,
}

impl PhoneConnection {
    /// Sends one encrypted RPC request and awaits its matching `rpc_result` frame.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, ClientError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(ActorCommand::Call {
                method: method.to_owned(),
                params,
                reply: reply_tx,
            })
            .map_err(|_| ClientError::Closed)?;
        reply_rx.await.map_err(|_| ClientError::Closed)?
    }

    /// Current active transport carrying outbound RPCs.
    pub fn active_route(&self) -> ActiveTransportRoute {
        *self.route_rx.borrow()
    }

    /// Subscribes to live transport route swaps (`TunnelOrRelay` <-> `TailnetDirect`/`LanDirect`).
    pub fn subscribe_route(&self) -> watch::Receiver<ActiveTransportRoute> {
        self.route_rx.clone()
    }

    /// Signals the actor to wipe session keys and close all transports.
    pub fn close(&self) {
        let _ = self.tx.send(ActorCommand::Close);
    }
}

type WsSink =
    futures_util::stream::SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, WsMessage>;
type WsStream = futures_util::stream::SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>;
type WsSendFuture = std::pin::Pin<Box<dyn std::future::Future<Output = (WsSink, bool)> + Send>>;

enum WsSinkSlot {
    Idle(WsSink),
    Sending(WsSendFuture),
    Closed,
}

impl WsSinkSlot {
    fn is_idle(&self) -> bool {
        matches!(self, Self::Idle(_))
    }

    fn start_binary(&mut self, bytes: Vec<u8>) {
        if let Self::Idle(mut sink) = std::mem::replace(self, Self::Closed) {
            *self = Self::Sending(Box::pin(async move {
                let ok = sink.send(WsMessage::Binary(bytes.into())).await.is_ok();
                (sink, ok)
            }));
        }
    }

    fn start_pong(&mut self, bytes: Vec<u8>) {
        if let Self::Idle(mut sink) = std::mem::replace(self, Self::Closed) {
            *self = Self::Sending(Box::pin(async move {
                let ok = sink.send(WsMessage::Pong(bytes.into())).await.is_ok();
                (sink, ok)
            }));
        }
    }

    async fn close_gracefully(&mut self) {
        let prev = std::mem::replace(self, Self::Closed);
        match prev {
            Self::Idle(mut sink) => {
                let _ = sink.close().await;
            }
            Self::Sending(fut) => {
                let (mut sink, _ok) = fut.await;
                let _ = sink.close().await;
            }
            Self::Closed => {}
        }
    }
}

struct ManagedTransport {
    sink_slot: WsSinkSlot,
    stream: WsStream,
    session: PhoneSession,
    scheduler: DualPriorityScheduler,
    reassembler: ChunkReassembler,
    heartbeat: HeartbeatTracker,
    pending_ws_pong: Option<Vec<u8>>,
}

impl ManagedTransport {
    fn from_client(
        client: PhoneClient,
        options: &PhoneConnectionOptions,
    ) -> (Self, VecDeque<PhoneInbound>) {
        let PhoneClient {
            sink,
            stream,
            session,
            reassembler,
            next_id: _,
            pending_events,
        } = client;
        (
            Self {
                sink_slot: WsSinkSlot::Idle(sink),
                stream,
                session,
                scheduler: DualPriorityScheduler::default(),
                reassembler,
                heartbeat: HeartbeatTracker::new(
                    options.heartbeat_interval,
                    options.heartbeat_timeout,
                ),
                pending_ws_pong: None,
            },
            pending_events,
        )
    }

    fn flush_next(&mut self) -> Result<(), ClientError> {
        if !self.sink_slot.is_idle() {
            return Ok(());
        }
        if let Some(pong_payload) = self.pending_ws_pong.take() {
            self.sink_slot.start_pong(pong_payload);
            return Ok(());
        }
        if let Some((_prio, bytes)) = self.scheduler.pop_next(0) {
            let sealed = self.session.seal_frame(&bytes)?;
            self.sink_slot.start_binary(sealed);
        }
        Ok(())
    }

    async fn close(&mut self) {
        self.scheduler.clear();
        self.session.close();
        self.sink_slot.close_gracefully().await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransportId {
    Primary,
    Direct,
}

enum TransportOutcome {
    KeepGoing,
    Routes(Vec<DirectRoute>),
    Revoked(u64),
    Drop,
}

type InflightMap = HashMap<u64, (TransportId, oneshot::Sender<Result<Value, ClientError>>)>;

fn handle_transport_msg(
    transport: &mut ManagedTransport,
    msg: Option<Result<WsMessage, tokio_tungstenite::tungstenite::Error>>,
    deliver_events: bool,
    transport_id: TransportId,
    inflight: &mut InflightMap,
    inbound_tx: &mpsc::UnboundedSender<PhoneInbound>,
) -> TransportOutcome {
    match msg {
        Some(Ok(WsMessage::Binary(data))) => {
            let opened = transport
                .session
                .open_frame(&data)
                .map_err(ClientError::Protocol)
                .and_then(|pt| {
                    transport
                        .reassembler
                        .feed_bytes(&pt)
                        .map_err(|_| ClientError::UnexpectedMessage)
                });
            let value = match opened {
                Ok(Reassembled::Pending) => return TransportOutcome::KeepGoing,
                Ok(Reassembled::Complete(v)) => v,
                Err(_) => return TransportOutcome::Drop,
            };
            if let Some(ts) = parse_ping_frame(&value) {
                let _ = transport.scheduler.enqueue_control(&make_pong_frame(ts));
                return TransportOutcome::KeepGoing;
            }
            if let Some(ts) = parse_pong_frame(&value) {
                transport.heartbeat.on_pong(ts, std::time::Instant::now());
                return TransportOutcome::KeepGoing;
            }
            if let Some(routes) = parse_routes_frame(&value) {
                return TransportOutcome::Routes(routes);
            }
            match value.get("kind").and_then(Value::as_str) {
                Some("rpc_result") => {
                    if let Some(id) = value.get("id").and_then(Value::as_u64)
                        && let Some((owner, _)) = inflight.get(&id)
                        && *owner == transport_id
                        && let Some((_, tx)) = inflight.remove(&id)
                    {
                        let res = value.get("result").cloned().unwrap_or(Value::Null);
                        let _ = tx.send(Ok(res));
                    }
                    TransportOutcome::KeepGoing
                }
                Some("event") => {
                    if deliver_events {
                        let event = value.get("event").cloned().unwrap_or(Value::Null);
                        let _ = inbound_tx.send(PhoneInbound::Event(event));
                    }
                    TransportOutcome::KeepGoing
                }
                _ => TransportOutcome::Drop,
            }
        }
        Some(Ok(WsMessage::Text(text))) => {
            match transport.session.receive_revocation(text.as_str()) {
                Ok(revoked_at_ms) => TransportOutcome::Revoked(revoked_at_ms),
                Err(_) => TransportOutcome::Drop,
            }
        }
        Some(Ok(WsMessage::Ping(p))) => {
            transport.pending_ws_pong = Some(p.to_vec());
            TransportOutcome::KeepGoing
        }
        Some(Ok(WsMessage::Pong(_))) => TransportOutcome::KeepGoing,
        Some(Ok(WsMessage::Close(_))) | Some(Ok(WsMessage::Frame(_))) | Some(Err(_)) | None => {
            TransportOutcome::Drop
        }
    }
}

async fn probe_direct_candidates(
    routes: Vec<DirectRoute>,
    paired_host: PairedHost,
    phone_keys: Arc<PhoneKeys>,
    include_signing_key: bool,
    probe_timeout: std::time::Duration,
    allow_loopback_direct: bool,
) -> Option<(ActiveTransportRoute, PhoneClient)> {
    for route in routes {
        let Ok(sock) = route.addr.parse::<SocketAddr>() else {
            continue;
        };
        if sock.port() == 0
            || sock.ip().is_unspecified()
            || sock.ip().is_multicast()
            || (sock.ip().is_loopback() && !allow_loopback_direct)
        {
            continue;
        }
        let ws_url = format!("ws://{sock}{MOBILE_REMOTE_WS_PATH}");
        let res = tokio::time::timeout(
            probe_timeout,
            PhoneClient::connect_ws_url(
                &ws_url,
                false,
                &paired_host,
                Arc::clone(&phone_keys),
                include_signing_key,
            ),
        )
        .await;
        if let Ok(Ok(client)) = res {
            let active = match route.kind {
                RouteKind::Tailnet => ActiveTransportRoute::TailnetDirect(sock),
                RouteKind::Lan | RouteKind::Ipv6 => ActiveTransportRoute::LanDirect(sock),
            };
            return Some((active, client));
        }
    }
    None
}

enum TransportEvent {
    SendDone((WsSink, bool)),
    Incoming(Option<Result<WsMessage, tokio_tungstenite::tungstenite::Error>>),
}

async fn drain_revocation(transport: &mut ManagedTransport) -> Option<u64> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(100);
    loop {
        let Ok(msg) = tokio::time::timeout_at(deadline, transport.stream.next()).await else {
            return None;
        };
        match msg {
            Some(Ok(WsMessage::Text(text))) => {
                return transport.session.receive_revocation(text.as_str()).ok();
            }
            Some(Ok(WsMessage::Binary(_) | WsMessage::Ping(_) | WsMessage::Pong(_))) => continue,
            Some(Ok(WsMessage::Close(_) | WsMessage::Frame(_))) | Some(Err(_)) | None => {
                return None;
            }
        }
    }
}

async fn next_transport_event(transport: &mut ManagedTransport) -> TransportEvent {
    let sink_slot = &mut transport.sink_slot;
    let stream = &mut transport.stream;
    tokio::select! {
        done = async {
            match sink_slot {
                WsSinkSlot::Sending(fut) => fut.await,
                WsSinkSlot::Idle(_) | WsSinkSlot::Closed => std::future::pending().await,
            }
        } => TransportEvent::SendDone(done),
        msg = stream.next() => TransportEvent::Incoming(msg),
    }
}

/// Connects a [`PhoneClient`] and spawns a single multiplexed actor returning a cloneable
/// [`PhoneConnection`] and an unbounded stream of [`PhoneInbound`] events / notices.
pub async fn connect_managed(
    endpoint: &RemoteEndpoint,
    paired_host: &PairedHost,
    phone_keys: Arc<PhoneKeys>,
    include_signing_key: bool,
) -> Result<(PhoneConnection, mpsc::UnboundedReceiver<PhoneInbound>), ClientError> {
    connect_managed_with_options(
        endpoint,
        paired_host,
        phone_keys,
        include_signing_key,
        PhoneConnectionOptions::default(),
    )
    .await
}

/// Connects a [`PhoneClient`] with configurable heartbeat intervals and opt-in direct-route
/// upgrade policy.
pub async fn connect_managed_with_options(
    endpoint: &RemoteEndpoint,
    paired_host: &PairedHost,
    phone_keys: Arc<PhoneKeys>,
    include_signing_key: bool,
    options: PhoneConnectionOptions,
) -> Result<(PhoneConnection, mpsc::UnboundedReceiver<PhoneInbound>), ClientError> {
    let client = PhoneClient::connect(
        endpoint,
        paired_host,
        Arc::clone(&phone_keys),
        include_signing_key,
    )
    .await?;
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ActorCommand>();
    let (inbound_tx, inbound_rx) = mpsc::unbounded_channel::<PhoneInbound>();
    let (route_tx, route_rx) = watch::channel(ActiveTransportRoute::TunnelOrRelay);

    let (primary_init, mut pending_events) = ManagedTransport::from_client(client, &options);
    while let Some(ev) = pending_events.pop_front() {
        let _ = inbound_tx.send(ev);
    }
    let paired_host_owned = paired_host.clone();

    tokio::spawn(async move {
        let mut primary = Some(primary_init);
        let mut direct: Option<(ActiveTransportRoute, ManagedTransport)> = None;
        let mut next_id = 1u64;
        let mut inflight: InflightMap = HashMap::new();
        let mut pending_routes: Option<Vec<DirectRoute>> = None;
        let mut probed_routes_snapshot: Option<Vec<DirectRoute>> = None;
        let mut probe_task: Option<
            tokio::task::JoinHandle<Option<(ActiveTransportRoute, PhoneClient)>>,
        > = None;
        let mut ready_direct: Option<(ActiveTransportRoute, ManagedTransport)> = None;

        let fail_all = |inflight: &mut InflightMap, make_err: &dyn Fn() -> ClientError| {
            for (_, (_, tx)) in inflight.drain() {
                let _ = tx.send(Err(make_err()));
            }
        };
        let fail_transport = |inflight: &mut InflightMap, target: TransportId| {
            let ids: Vec<u64> = inflight
                .iter()
                .filter_map(|(id, (owner, _))| (*owner == target).then_some(*id))
                .collect();
            for id in ids {
                if let Some((_, tx)) = inflight.remove(&id) {
                    let _ = tx.send(Err(ClientError::Closed));
                }
            }
        };

        loop {
            // Perform atomic idle-window hot-swap whenever a probed Direct session is ready.
            if inflight.is_empty()
                && direct.is_none()
                && let Some((route, conn)) = ready_direct.take()
            {
                direct = Some((route, conn));
                route_tx.send_replace(route);
            }

            // Launch Direct probe only during an idle RPC window (`in_flight_rpcs == 0`).
            if options.enable_direct_upgrade
                && inflight.is_empty()
                && direct.is_none()
                && ready_direct.is_none()
                && probe_task.is_none()
                && let Some(routes) = pending_routes.as_ref()
                && !routes.is_empty()
                && probed_routes_snapshot.as_ref() != Some(routes)
            {
                let snapshot = routes.clone();
                probed_routes_snapshot = Some(snapshot.clone());
                let host_clone = paired_host_owned.clone();
                let keys_clone = Arc::clone(&phone_keys);
                let probe_timeout = options.direct_probe_timeout;
                let allow_loopback = options.allow_loopback_direct;
                probe_task = Some(tokio::spawn(async move {
                    probe_direct_candidates(
                        snapshot,
                        host_clone,
                        keys_clone,
                        include_signing_key,
                        probe_timeout,
                        allow_loopback,
                    )
                    .await
                }));
            }

            if let Some(p) = primary.as_mut()
                && p.flush_next().is_err()
            {
                p.close().await;
                primary = None;
                fail_transport(&mut inflight, TransportId::Primary);
                if direct.is_none() {
                    let _ = inbound_tx.send(PhoneInbound::Closed);
                    break;
                }
            }
            if let Some((_, d)) = direct.as_mut()
                && d.flush_next().is_err()
            {
                d.close().await;
                direct = None;
                fail_transport(&mut inflight, TransportId::Direct);
                route_tx.send_replace(ActiveTransportRoute::TunnelOrRelay);
                if primary.is_none() {
                    let _ = inbound_tx.send(PhoneInbound::Closed);
                    break;
                }
            }

            let next_deadline = match (primary.as_ref(), direct.as_ref()) {
                (Some(p), Some((_, d))) => {
                    p.heartbeat.next_deadline().min(d.heartbeat.next_deadline())
                }
                (Some(p), None) => p.heartbeat.next_deadline(),
                (None, Some((_, d))) => d.heartbeat.next_deadline(),
                (None, None) => {
                    fail_all(&mut inflight, &|| ClientError::Closed);
                    let _ = inbound_tx.send(PhoneInbound::Closed);
                    break;
                }
            };
            let hb_instant = tokio::time::Instant::from_std(next_deadline);

            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(ActorCommand::Call { method, params, reply }) => {
                            let id = next_id;
                            next_id = next_id.saturating_add(1);
                            let req = json!({
                                "kind": "rpc",
                                "id": id,
                                "method": method,
                                "params": params,
                            });
                            let bytes = match serde_json::to_vec(&req) {
                                Ok(b) => b,
                                Err(err) => {
                                    let _ = reply.send(Err(ClientError::Json(err)));
                                    continue;
                                }
                            };
                            let (owner, target) = if let Some((_, d)) = direct.as_mut() {
                                (TransportId::Direct, d)
                            } else if let Some(p) = primary.as_mut() {
                                (TransportId::Primary, p)
                            } else {
                                let _ = reply.send(Err(ClientError::Closed));
                                continue;
                            };
                            if target.scheduler.enqueue_auto(bytes).is_err() {
                                let _ = reply.send(Err(ClientError::UnexpectedMessage));
                                continue;
                            }
                            inflight.insert(id, (owner, reply));
                        }
                        Some(ActorCommand::Close) | None => {
                            if let Some(handle) = probe_task.take() {
                                handle.abort();
                            }
                            if let Some((_, mut rd)) = ready_direct.take() {
                                rd.close().await;
                            }
                            if let Some((_, mut d)) = direct.take() {
                                d.close().await;
                            }
                            if let Some(mut p) = primary.take() {
                                p.close().await;
                            }
                            fail_all(&mut inflight, &|| ClientError::Closed);
                            route_tx.send_replace(ActiveTransportRoute::TunnelOrRelay);
                            let _ = inbound_tx.send(PhoneInbound::Closed);
                            break;
                        }
                    }
                }
                _ = tokio::time::sleep_until(hb_instant) => {
                    let now = std::time::Instant::now();
                    let now_ms = crate::now_unix_ms();
                    if let Some((_, d)) = direct.as_mut() {
                        if d.heartbeat.is_timed_out(now) {
                            d.close().await;
                            direct = None;
                            fail_transport(&mut inflight, TransportId::Direct);
                            route_tx.send_replace(ActiveTransportRoute::TunnelOrRelay);
                        } else if let Some(ping) = d.heartbeat.poll_ping(now, now_ms) {
                            let _ = d.scheduler.enqueue_control(&ping);
                        }
                    }
                    if let Some(p) = primary.as_mut() {
                        if p.heartbeat.is_timed_out(now) {
                            p.close().await;
                            primary = None;
                            fail_transport(&mut inflight, TransportId::Primary);
                        } else if let Some(ping) = p.heartbeat.poll_ping(now, now_ms) {
                            let _ = p.scheduler.enqueue_control(&ping);
                        }
                    }
                    if primary.is_none() && direct.is_none() {
                        fail_all(&mut inflight, &|| ClientError::Closed);
                        let _ = inbound_tx.send(PhoneInbound::Closed);
                        break;
                    }
                }
                probe_res = async {
                    match probe_task.as_mut() {
                        Some(handle) => handle.await,
                        None => std::future::pending().await,
                    }
                } => {
                    probe_task = None;
                    if let Ok(Some((route, client))) = probe_res {
                        let (mut conn, mut extra_events) = ManagedTransport::from_client(client, &options);
                        while let Some(ev) = extra_events.pop_front() {
                            let _ = inbound_tx.send(ev);
                        }
                        if inflight.is_empty() && direct.is_none() {
                            direct = Some((route, conn));
                            route_tx.send_replace(route);
                        } else if direct.is_none() {
                            ready_direct = Some((route, conn));
                        } else {
                            conn.close().await;
                        }
                    }
                }
                ev = async {
                    match primary.as_mut() {
                        Some(p) => next_transport_event(p).await,
                        None => std::future::pending().await,
                    }
                } => {
                    match ev {
                        TransportEvent::SendDone((sink, ok)) => {
                            if let Some(p) = primary.as_mut() {
                                p.sink_slot = WsSinkSlot::Idle(sink);
                                if !ok {
                                    if let Some(revoked_at_ms) = drain_revocation(p).await {
                                        if let Some(handle) = probe_task.take() {
                                            handle.abort();
                                        }
                                        if let Some((_, mut rd)) = ready_direct.take() {
                                            rd.close().await;
                                        }
                                        if let Some((_, mut d)) = direct.take() {
                                            d.close().await;
                                        }
                                        if let Some(mut p) = primary.take() {
                                            p.close().await;
                                        }
                                        fail_all(&mut inflight, &|| ClientError::Revoked {
                                            revoked_at_ms,
                                        });
                                        route_tx.send_replace(ActiveTransportRoute::TunnelOrRelay);
                                        let _ = inbound_tx
                                            .send(PhoneInbound::Revoked { revoked_at_ms });
                                        break;
                                    }
                                    p.close().await;
                                    primary = None;
                                    fail_transport(&mut inflight, TransportId::Primary);
                                    if direct.is_none() {
                                        let _ = inbound_tx.send(PhoneInbound::Closed);
                                        break;
                                    }
                                }
                            }
                        }
                        TransportEvent::Incoming(msg) => {
                            let deliver_events = direct.is_none();
                            let outcome = if let Some(p) = primary.as_mut() {
                                handle_transport_msg(
                                    p,
                                    msg,
                                    deliver_events,
                                    TransportId::Primary,
                                    &mut inflight,
                                    &inbound_tx,
                                )
                            } else {
                                TransportOutcome::KeepGoing
                            };
                            match outcome {
                                TransportOutcome::KeepGoing => {}
                                TransportOutcome::Routes(routes) => {
                                    if pending_routes.as_ref() != Some(&routes) {
                                        probed_routes_snapshot = None;
                                    }
                                    pending_routes = Some(routes);
                                }
                                TransportOutcome::Revoked(revoked_at_ms) => {
                                    if let Some(handle) = probe_task.take() {
                                        handle.abort();
                                    }
                                    if let Some((_, mut rd)) = ready_direct.take() {
                                        rd.close().await;
                                    }
                                    if let Some((_, mut d)) = direct.take() {
                                        d.close().await;
                                    }
                                    if let Some(mut p) = primary.take() {
                                        p.close().await;
                                    }
                                    fail_all(&mut inflight, &|| ClientError::Revoked { revoked_at_ms });
                                    route_tx.send_replace(ActiveTransportRoute::TunnelOrRelay);
                                    let _ = inbound_tx.send(PhoneInbound::Revoked { revoked_at_ms });
                                    break;
                                }
                                TransportOutcome::Drop => {
                                    if let Some(mut p) = primary.take() {
                                        p.close().await;
                                    }
                                    fail_transport(&mut inflight, TransportId::Primary);
                                    if direct.is_none() {
                                        let _ = inbound_tx.send(PhoneInbound::Closed);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                ev = async {
                    match direct.as_mut() {
                        Some((_, d)) => next_transport_event(d).await,
                        None => std::future::pending().await,
                    }
                } => {
                    match ev {
                        TransportEvent::SendDone((sink, ok)) => {
                            if let Some((_, mut d)) = direct.take() {
                                d.sink_slot = WsSinkSlot::Idle(sink);
                                if ok {
                                    direct = Some((*route_tx.borrow(), d));
                                } else if let Some(revoked_at_ms) = drain_revocation(&mut d).await {
                                    if let Some(handle) = probe_task.take() {
                                        handle.abort();
                                    }
                                    if let Some((_, mut rd)) = ready_direct.take() {
                                        rd.close().await;
                                    }
                                    d.close().await;
                                    if let Some(mut p) = primary.take() {
                                        p.close().await;
                                    }
                                    fail_all(&mut inflight, &|| ClientError::Revoked {
                                        revoked_at_ms,
                                    });
                                    route_tx.send_replace(ActiveTransportRoute::TunnelOrRelay);
                                    let _ =
                                        inbound_tx.send(PhoneInbound::Revoked { revoked_at_ms });
                                    break;
                                } else {
                                    d.close().await;
                                    fail_transport(&mut inflight, TransportId::Direct);
                                    route_tx.send_replace(ActiveTransportRoute::TunnelOrRelay);
                                    if primary.is_none() {
                                        let _ = inbound_tx.send(PhoneInbound::Closed);
                                        break;
                                    }
                                }
                            }
                        }
                        TransportEvent::Incoming(msg) => {
                            let outcome = if let Some((_, d)) = direct.as_mut() {
                                handle_transport_msg(
                                    d,
                                    msg,
                                    true,
                                    TransportId::Direct,
                                    &mut inflight,
                                    &inbound_tx,
                                )
                            } else {
                                TransportOutcome::KeepGoing
                            };
                            match outcome {
                                TransportOutcome::KeepGoing => {}
                                TransportOutcome::Routes(routes) => {
                                    pending_routes = Some(routes);
                                }
                                TransportOutcome::Revoked(revoked_at_ms) => {
                                    if let Some(handle) = probe_task.take() {
                                        handle.abort();
                                    }
                                    if let Some((_, mut rd)) = ready_direct.take() {
                                        rd.close().await;
                                    }
                                    if let Some((_, mut d)) = direct.take() {
                                        d.close().await;
                                    }
                                    if let Some(mut p) = primary.take() {
                                        p.close().await;
                                    }
                                    fail_all(&mut inflight, &|| ClientError::Revoked { revoked_at_ms });
                                    route_tx.send_replace(ActiveTransportRoute::TunnelOrRelay);
                                    let _ = inbound_tx.send(PhoneInbound::Revoked { revoked_at_ms });
                                    break;
                                }
                                TransportOutcome::Drop => {
                                    if let Some((_, mut d)) = direct.take() {
                                        d.close().await;
                                    }
                                    fail_transport(&mut inflight, TransportId::Direct);
                                    route_tx.send_replace(ActiveTransportRoute::TunnelOrRelay);
                                    if primary.is_none() {
                                        let _ = inbound_tx.send(PhoneInbound::Closed);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    Ok((
        PhoneConnection {
            tx: cmd_tx,
            route_rx,
        },
        inbound_rx,
    ))
}

pub(crate) fn webpki_tls_config(label: &str) -> Result<Arc<ClientConfig>, ClientError> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // Reuse `ring` (same TLS provider as `byok-rust`'s `reqwest`) so mixed CryptoProviders never panic.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| ClientError::InvalidEndpoint(label.to_owned()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

async fn post_json(target: &PairTarget, body: &str) -> Result<(u16, Vec<u8>), ClientError> {
    match target {
        PairTarget::LoopbackHttp { port, path } => {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, *port));
            let mut stream = TcpStream::connect(addr).await?;
            let req = format!(
                "POST {path} HTTP/1.1\r\n\
                 Host: 127.0.0.1:{port}\r\n\
                 User-Agent: BokiRemote/0.1\r\n\
                 Accept: application/json\r\n\
                 Content-Type: application/json\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n\
                 {body}",
                body.len()
            );
            stream.write_all(req.as_bytes()).await?;
            stream.flush().await?;
            read_http_response(stream).await
        }
        PairTarget::Https { host, port, path } => {
            let connector = TlsConnector::from(webpki_tls_config(host)?);
            let tcp = TcpStream::connect((host.as_str(), *port)).await?;
            let server_name = ServerName::try_from(host.clone())
                .map_err(|_| ClientError::InvalidEndpoint(host.clone()))?;
            let mut tls = connector.connect(server_name, tcp).await?;
            let host_header = if *port == 443 {
                host.clone()
            } else {
                format!("{host}:{port}")
            };
            let req = format!(
                "POST {path} HTTP/1.1\r\n\
                 Host: {host_header}\r\n\
                 User-Agent: BokiRemote/0.1\r\n\
                 Accept: application/json\r\n\
                 Content-Type: application/json\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n\
                 {body}",
                body.len()
            );
            tls.write_all(req.as_bytes()).await?;
            tls.flush().await?;
            read_http_response(tls).await
        }
    }
}

async fn read_http_response<R: AsyncReadExt + Unpin>(
    stream: R,
) -> Result<(u16, Vec<u8>), ClientError> {
    let mut reader = BufReader::new(stream);
    let mut total = 0usize;
    let status_line = read_header_line(&mut reader, &mut total).await?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or(ClientError::UnexpectedMessage)?
        .parse()
        .map_err(|_| ClientError::UnexpectedMessage)?;

    let mut headers = Vec::new();
    loop {
        let line = read_header_line(&mut reader, &mut total).await?;
        if line == "\r\n" || line == "\n" {
            break;
        }
        let trimmed = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .ok_or(ClientError::UnexpectedMessage)?;
        let (name, value) = trimmed
            .split_once(':')
            .ok_or(ClientError::UnexpectedMessage)?;
        headers.push((
            name.trim().to_ascii_lowercase(),
            value.trim_matches(|c| c == ' ' || c == '\t').to_owned(),
        ));
    }

    let has_framing = headers
        .iter()
        .any(|(name, _)| name == "content-length" || name == "transfer-encoding");
    let body = if has_framing {
        read_bounded_body(&mut reader, &headers, DEFAULT_MAX_PAIR_BODY_BYTES)
            .await
            .map_err(|_| ClientError::UnexpectedMessage)?
    } else {
        let mut buf = Vec::new();
        reader
            .take(DEFAULT_MAX_PAIR_BODY_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .await?;
        if buf.len() > DEFAULT_MAX_PAIR_BODY_BYTES {
            return Err(ClientError::UnexpectedMessage);
        }
        buf
    };
    Ok((status, body))
}

async fn read_header_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    total: &mut usize,
) -> Result<String, ClientError> {
    let mut raw = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Err(ClientError::UnexpectedMessage);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            *total = total
                .checked_add(take)
                .ok_or(ClientError::UnexpectedMessage)?;
            if *total > DEFAULT_MAX_HEAD_BYTES {
                return Err(ClientError::UnexpectedMessage);
            }
            raw.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let take = available.len();
        *total = total
            .checked_add(take)
            .ok_or(ClientError::UnexpectedMessage)?;
        if *total > DEFAULT_MAX_HEAD_BYTES {
            return Err(ClientError::UnexpectedMessage);
        }
        raw.extend_from_slice(available);
        reader.consume(take);
    }
    String::from_utf8(raw).map_err(|_| ClientError::UnexpectedMessage)
}
