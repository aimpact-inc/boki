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
use tokio::sync::{mpsc, oneshot};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async, connect_async_tls_with_config,
};
use url::Url;
use zeroize::Zeroizing;

use crate::contract::{MOBILE_REMOTE_PAIR_PATH, MOBILE_REMOTE_WS_PATH};
use crate::framing::{DEFAULT_MAX_HEAD_BYTES, DEFAULT_MAX_PAIR_BODY_BYTES, read_bounded_body};
use crate::rng::OsRng;

/// Target endpoint for a paired Host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteEndpoint {
    /// User-owned HTTPS/WSS tunnel (`wss://...` only; publicly trusted webpki TLS roots).
    Wss(Url),
    /// Explicit loopback `127.0.0.1` endpoint behind a local tunnel terminator or integration test.
    LoopbackWs { port: u16 },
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
        let mut session = PhoneSession::new(paired_host, phone_keys)?;
        let ws_url = endpoint.ws_url();
        let (ws, _resp) = match endpoint {
            RemoteEndpoint::Wss(_) => {
                let connector = Connector::Rustls(webpki_tls_config(&ws_url)?);
                connect_async_tls_with_config(&ws_url, None, false, Some(connector)).await?
            }
            RemoteEndpoint::LoopbackWs { .. } => connect_async(&ws_url).await?,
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
                    let value: Value = serde_json::from_slice(&pt)?;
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
                    let value: Value = serde_json::from_slice(&pt)?;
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

fn parse_loopback_override(raw: &str) -> Option<u16> {
    let parsed = Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "ws")
        || parsed.host_str()? != "127.0.0.1"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
    {
        return None;
    }
    parsed.port().filter(|p| *p > 0)
}

fn resolve_endpoint_against_pinned(
    tunnel_input: Option<&str>,
    pinned_host_url: &str,
    allow_loopback_override: bool,
) -> Result<RemoteEndpoint, ClientError> {
    let trimmed = tunnel_input.map(str::trim).filter(|s| !s.is_empty());
    let Some(raw) = trimmed else {
        return RemoteEndpoint::from_wss_url(pinned_host_url);
    };
    if let Some(port) = parse_loopback_override(raw) {
        if allow_loopback_override {
            return Ok(RemoteEndpoint::LoopbackWs { port });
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
/// Empty input uses `qr.host_url()`. A literal `http://127.0.0.1:<port>` or `ws://127.0.0.1:<port>`
/// override is accepted only when `allow_loopback_override` is `true` (debug / test builds).
pub fn resolve_pairing_endpoint(
    tunnel_input: &str,
    qr: &QrPayload,
    allow_loopback_override: bool,
) -> Result<RemoteEndpoint, ClientError> {
    resolve_endpoint_against_pinned(Some(tunnel_input), qr.host_url(), allow_loopback_override)
}

/// Validates an optional transport override against an already paired [`PairedHost`] origin.
pub fn resolve_paired_endpoint(
    tunnel_override: Option<&str>,
    paired: &PairedHost,
    allow_loopback_override: bool,
) -> Result<RemoteEndpoint, ClientError> {
    resolve_endpoint_against_pinned(tunnel_override, paired.host_url(), allow_loopback_override)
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

enum ActorCommand {
    Call {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value, ClientError>>,
    },
    Close,
}

/// Deadlock-free concurrent handle to a live [`PhoneSession`] actor loop.
///
/// Outbound [`Self::call`] invocations multiplex cleanly alongside background inbound push events
/// and Host-authenticated `RevocationNotice` frames via a single `tokio::select!` task.
#[derive(Clone, Debug)]
pub struct PhoneConnection {
    tx: mpsc::UnboundedSender<ActorCommand>,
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

    /// Signals the actor to wipe session keys and close the WebSocket transport.
    pub fn close(&self) {
        let _ = self.tx.send(ActorCommand::Close);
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
    let client =
        PhoneClient::connect(endpoint, paired_host, phone_keys, include_signing_key).await?;
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ActorCommand>();
    let (inbound_tx, inbound_rx) = mpsc::unbounded_channel::<PhoneInbound>();

    let PhoneClient {
        mut sink,
        mut stream,
        mut session,
        mut next_id,
        mut pending_events,
    } = client;

    while let Some(ev) = pending_events.pop_front() {
        let _ = inbound_tx.send(ev);
    }

    tokio::spawn(async move {
        let mut inflight: HashMap<u64, oneshot::Sender<Result<Value, ClientError>>> =
            HashMap::new();
        let fail_all =
            |inflight: &mut HashMap<u64, oneshot::Sender<Result<Value, ClientError>>>,
             make_err: &dyn Fn() -> ClientError| {
                for (_, tx) in inflight.drain() {
                    let _ = tx.send(Err(make_err()));
                }
            };

        loop {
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
                            let sealed = match serde_json::to_vec(&req)
                                .map_err(ClientError::Json)
                                .and_then(|pt| session.seal_frame(&pt).map_err(ClientError::Protocol))
                            {
                                Ok(bytes) => bytes,
                                Err(err) => {
                                    let _ = reply.send(Err(err));
                                    continue;
                                }
                            };
                            inflight.insert(id, reply);
                            if let Err(err) = sink.send(WsMessage::Binary(sealed.into())).await {
                                session.close();
                                if let Some(tx) = inflight.remove(&id) {
                                    let _ = tx.send(Err(ClientError::WebSocket(err)));
                                }
                                fail_all(&mut inflight, &|| ClientError::Closed);
                                let _ = inbound_tx.send(PhoneInbound::Closed);
                                break;
                            }
                        }
                        Some(ActorCommand::Close) | None => {
                            session.close();
                            fail_all(&mut inflight, &|| ClientError::Closed);
                            let _ = sink.close().await;
                            let _ = inbound_tx.send(PhoneInbound::Closed);
                            break;
                        }
                    }
                }
                msg = stream.next() => {
                    match msg {
                        Some(Ok(WsMessage::Binary(data))) => {
                            let opened = session
                                .open_frame(&data)
                                .map_err(ClientError::Protocol)
                                .and_then(|pt| serde_json::from_slice::<Value>(&pt).map_err(ClientError::Json));
                            match opened {
                                Ok(value) => match value.get("kind").and_then(Value::as_str) {
                                    Some("rpc_result") => {
                                        if let Some(id) = value.get("id").and_then(Value::as_u64)
                                            && let Some(tx) = inflight.remove(&id)
                                        {
                                            let res = value.get("result").cloned().unwrap_or(Value::Null);
                                            let _ = tx.send(Ok(res));
                                        }
                                    }
                                    Some("event") => {
                                        let event = value.get("event").cloned().unwrap_or(Value::Null);
                                        let _ = inbound_tx.send(PhoneInbound::Event(event));
                                    }
                                    _ => {
                                        session.close();
                                        fail_all(&mut inflight, &|| ClientError::UnexpectedMessage);
                                        let _ = inbound_tx.send(PhoneInbound::Closed);
                                        break;
                                    }
                                },
                                Err(_) => {
                                    session.close();
                                    fail_all(&mut inflight, &|| ClientError::UnexpectedMessage);
                                    let _ = inbound_tx.send(PhoneInbound::Closed);
                                    break;
                                }
                            }
                        }
                        Some(Ok(WsMessage::Text(text))) => {
                            match session.receive_revocation(text.as_str()) {
                                Ok(revoked_at_ms) => {
                                    session.close();
                                    fail_all(&mut inflight, &|| ClientError::Revoked { revoked_at_ms });
                                    let _ = inbound_tx.send(PhoneInbound::Revoked { revoked_at_ms });
                                }
                                Err(_) => {
                                    session.close();
                                    fail_all(&mut inflight, &|| ClientError::UnexpectedMessage);
                                    let _ = inbound_tx.send(PhoneInbound::Closed);
                                }
                            }
                            break;
                        }
                        Some(Ok(WsMessage::Ping(p))) => {
                            let _ = sink.send(WsMessage::Pong(p)).await;
                        }
                        Some(Ok(WsMessage::Pong(_))) => {}
                        Some(Ok(WsMessage::Close(_))) | None => {
                            session.close();
                            fail_all(&mut inflight, &|| ClientError::Closed);
                            let _ = inbound_tx.send(PhoneInbound::Closed);
                            break;
                        }
                        Some(Ok(WsMessage::Frame(_))) => {
                            session.close();
                            fail_all(&mut inflight, &|| ClientError::UnexpectedMessage);
                            let _ = inbound_tx.send(PhoneInbound::Closed);
                            break;
                        }
                        Some(Err(_)) => {
                            session.close();
                            fail_all(&mut inflight, &|| ClientError::Closed);
                            let _ = inbound_tx.send(PhoneInbound::Closed);
                            break;
                        }
                    }
                }
            }
        }
    });

    Ok((PhoneConnection { tx: cmd_tx }, inbound_rx))
}

fn webpki_tls_config(label: &str) -> Result<Arc<ClientConfig>, ClientError> {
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
