//! Keyless push wake adapters for waking an offline desktop Host without embedding APNs/FCM
//! certificates, signing keys, or user plaintext.

use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rustls::RootCertStore;
use rustls_pki_types::ServerName;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::Url;

use byok_relay_wire::{PushWakeProvider, PushWakeTarget, validate_wake_target};

/// Default timeout for outbound webhook wake calls.
pub const DEFAULT_WAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Why the relay requested a wake notification for an offline room.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushWakeReason {
    PairRequest,
    PhoneWs,
}

impl PushWakeReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PairRequest => "pair_request",
            Self::PhoneWs => "phone_ws",
        }
    }
}

/// Opaque metadata emitted to a [`PushWakeAdapter`] when a room's Host is offline.
///
/// Never contains pairing secrets, session keys, message bodies, or decrypted content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushWakeEvent {
    pub host_key_id: String,
    pub reason: PushWakeReason,
    pub target: PushWakeTarget,
    pub timestamp_ms: u64,
}

/// Errors produced by a [`PushWakeAdapter`].
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum WakeError {
    #[error("invalid wake target: {0}")]
    InvalidTarget(String),
    #[error("keyless stub provider cannot deliver without external operator bridge: {0}")]
    KeylessStub(&'static str),
    #[error("webhook wake request timed out")]
    Timeout,
    #[error("webhook wake transport failed: {0}")]
    Transport(String),
    #[error("webhook wake returned non-2xx HTTP status {0}")]
    HttpStatus(u16),
}

/// Keyless outbound wake hook invoked when a request arrives for an offline room with a
/// registered [`PushWakeTarget`].
#[async_trait]
pub trait PushWakeAdapter: Send + Sync + std::fmt::Debug {
    async fn wake(&self, event: PushWakeEvent) -> Result<(), WakeError>;
}

/// Default adapter that accepts wake events and performs no network I/O.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopWakeAdapter;

#[async_trait]
impl PushWakeAdapter for NoopWakeAdapter {
    async fn wake(&self, _event: PushWakeEvent) -> Result<(), WakeError> {
        Ok(())
    }
}

/// In-memory wake recorder for deterministic tests.
#[derive(Clone, Debug, Default)]
pub struct MemoryWakeRecorder {
    events: Arc<Mutex<Vec<PushWakeEvent>>>,
}

impl MemoryWakeRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<PushWakeEvent> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn clear(&self) {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

#[async_trait]
impl PushWakeAdapter for MemoryWakeRecorder {
    async fn wake(&self, event: PushWakeEvent) -> Result<(), WakeError> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event);
        Ok(())
    }
}

/// Keyless webhook wake dispatcher.
///
/// Supports operator-supplied HTTPS webhook endpoints (and loopback HTTP only when explicitly
/// enabled for tests). `apns_stub` and `fcm_stub` intentionally hold no certificates or service
/// account secrets and fail closed with [`WakeError::KeylessStub`]; real push credentials belong
/// strictly in an external operator-controlled bridge outside `boki-relay`.
#[derive(Clone, Debug)]
pub struct WebhookWakeAdapter {
    allow_loopback: bool,
    timeout: Duration,
}

impl Default for WebhookWakeAdapter {
    fn default() -> Self {
        Self {
            allow_loopback: false,
            timeout: DEFAULT_WAKE_TIMEOUT,
        }
    }
}

impl WebhookWakeAdapter {
    pub fn new(allow_loopback: bool, timeout: Duration) -> Self {
        Self {
            allow_loopback,
            timeout,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WebhookPayload<'a> {
    host_key_id: &'a str,
    reason: &'a str,
    opaque_token: &'a str,
    timestamp_ms: u64,
}

#[async_trait]
impl PushWakeAdapter for WebhookWakeAdapter {
    async fn wake(&self, event: PushWakeEvent) -> Result<(), WakeError> {
        validate_wake_target(&event.target)
            .map_err(|err| WakeError::InvalidTarget(err.to_string()))?;

        match event.target.provider {
            PushWakeProvider::Noop => Ok(()),
            // Keyless boundary: boki-relay never stores APNs .p8/.p12 or FCM service credentials.
            PushWakeProvider::ApnsStub => Err(WakeError::KeylessStub("apns_stub")),
            PushWakeProvider::FcmStub => Err(WakeError::KeylessStub("fcm_stub")),
            PushWakeProvider::Webhook => {
                let url = Url::parse(&event.target.endpoint)
                    .map_err(|err| WakeError::InvalidTarget(err.to_string()))?;
                let is_tls = match url.scheme() {
                    "https" => true,
                    "http" if self.allow_loopback && is_loopback_host(&url) => false,
                    _ => {
                        return Err(WakeError::InvalidTarget(
                            "webhook endpoint must use https:// (loopback http:// requires opt-in)"
                                .to_owned(),
                        ));
                    }
                };
                let host = url
                    .host_str()
                    .ok_or_else(|| WakeError::InvalidTarget("missing host".to_owned()))?
                    .to_owned();
                let port = url
                    .port_or_known_default()
                    .ok_or_else(|| WakeError::InvalidTarget("missing port".to_owned()))?;
                let mut path_and_query = url.path().to_owned();
                if path_and_query.is_empty() {
                    path_and_query.push('/');
                }
                if let Some(query) = url.query() {
                    path_and_query.push('?');
                    path_and_query.push_str(query);
                }

                let payload = serde_json::to_vec(&WebhookPayload {
                    host_key_id: &event.host_key_id,
                    reason: event.reason.as_str(),
                    opaque_token: &event.target.opaque_token,
                    timestamp_ms: event.timestamp_ms,
                })
                .map_err(|err| WakeError::Transport(err.to_string()))?;

                let host_header = if url.port().is_some() {
                    format!("{host}:{port}")
                } else {
                    host.clone()
                };
                let request = format!(
                    "POST {path_and_query} HTTP/1.1\r\n\
                     Host: {host_header}\r\n\
                     Content-Type: application/json\r\n\
                     Content-Length: {}\r\n\
                     Connection: close\r\n\r\n",
                    payload.len()
                );

                let addr = format!("{host}:{port}");
                tokio::time::timeout(
                    self.timeout,
                    send_webhook_request(&addr, &host, is_tls, request.as_bytes(), &payload),
                )
                .await
                .map_err(|_| WakeError::Timeout)?
            }
        }
    }
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

async fn send_webhook_request(
    addr: &str,
    host: &str,
    is_tls: bool,
    head: &[u8],
    body: &[u8],
) -> Result<(), WakeError> {
    let tcp = TcpStream::connect(addr)
        .await
        .map_err(|err| WakeError::Transport(err.to_string()))?;

    let mut wire = Vec::with_capacity(head.len() + body.len());
    wire.extend_from_slice(head);
    wire.extend_from_slice(body);

    let status_buf = if is_tls {
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // Reuse `ring` (same TLS provider as `boki-remote`) to avoid adding `aws-lc-rs`.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| WakeError::Transport(err.to_string()))?
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(config));
        let clean_host = host.trim_matches(|c| c == '[' || c == ']');
        let server_name = ServerName::try_from(clean_host.to_owned())
            .map_err(|err| WakeError::InvalidTarget(err.to_string()))?;
        let mut tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|err| WakeError::Transport(err.to_string()))?;
        tls.write_all(&wire)
            .await
            .map_err(|err| WakeError::Transport(err.to_string()))?;
        tls.flush()
            .await
            .map_err(|err| WakeError::Transport(err.to_string()))?;
        read_status_line(&mut tls).await?
    } else {
        let mut tcp = tcp;
        tcp.write_all(&wire)
            .await
            .map_err(|err| WakeError::Transport(err.to_string()))?;
        tcp.flush()
            .await
            .map_err(|err| WakeError::Transport(err.to_string()))?;
        read_status_line(&mut tcp).await?
    };

    let first_line = String::from_utf8_lossy(&status_buf);
    let status = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| WakeError::Transport("malformed HTTP response".to_owned()))?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(WakeError::HttpStatus(status))
    }
}

async fn read_status_line<R: AsyncReadExt + Unpin>(reader: &mut R) -> Result<Vec<u8>, WakeError> {
    let mut buf = vec![0u8; 256];
    let n = reader
        .read(&mut buf)
        .await
        .map_err(|err| WakeError::Transport(err.to_string()))?;
    if n == 0 {
        return Err(WakeError::Transport("empty HTTP response".to_owned()));
    }
    buf.truncate(n);
    Ok(buf)
}
