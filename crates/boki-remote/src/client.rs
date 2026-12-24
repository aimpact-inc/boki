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

use std::collections::VecDeque;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use byok_wire::direct_channel::{
    PairedHost, PendingPairing, PhoneKeys, PhoneSession, QrPayload, ServerAnswer,
};
use futures_util::{SinkExt, StreamExt};
use rustls::ClientConfig;
use rustls_pki_types::ServerName;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use url::Url;

use crate::listener::{MOBILE_REMOTE_PAIR_PATH, MOBILE_REMOTE_WS_PATH};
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
        let (ws, _resp) = connect_async(&ws_url).await?;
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

async fn post_json(target: &PairTarget, body: &str) -> Result<(u16, Vec<u8>), ClientError> {
    match target {
        PairTarget::LoopbackHttp { port, path } => {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, *port));
            let mut stream = TcpStream::connect(addr).await?;
            let req = format!(
                "POST {path} HTTP/1.1\r\n\
                 Host: 127.0.0.1:{port}\r\n\
                 Content-Type: application/json\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n\
                 {body}",
                body.len()
            );
            stream.write_all(req.as_bytes()).await?;
            stream.flush().await?;
            let mut resp = Vec::new();
            stream.read_to_end(&mut resp).await?;
            parse_http_response(&resp)
        }
        PairTarget::Https { host, port, path } => {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            // Reuse `ring` (same TLS provider as `byok-rust`'s `reqwest`) to avoid C/CMake deps.
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|_| ClientError::InvalidEndpoint(host.clone()))?
                .with_root_certificates(roots)
                .with_no_client_auth();
            let connector = TlsConnector::from(Arc::new(config));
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
                 Content-Type: application/json\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n\
                 {body}",
                body.len()
            );
            tls.write_all(req.as_bytes()).await?;
            tls.flush().await?;
            let mut resp = Vec::new();
            tls.read_to_end(&mut resp).await?;
            parse_http_response(&resp)
        }
    }
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>), ClientError> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or(ClientError::UnexpectedMessage)?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| ClientError::UnexpectedMessage)?;
    let body = raw[split + 4..].to_vec();
    let status_line = head.lines().next().ok_or(ClientError::UnexpectedMessage)?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or(ClientError::UnexpectedMessage)?
        .parse()
        .map_err(|_| ClientError::UnexpectedMessage)?;
    Ok((status, body))
}
