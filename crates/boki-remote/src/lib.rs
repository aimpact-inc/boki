//! Mobile remote control boundary for Boki Desktop & Mobile (Rust port and hardening of
//! `byok-sdk` `ADR-0079`, extended with P5 dual-priority framing, outbound Host Relay connector,
//! and opt-in `LAN / Tailnet Direct` hot-swap + fallback).
//!
//! All cryptography, pairing, handshake, activation, revocation notices, and padded AEAD framing
//! reuse [`byok_wire::direct_channel`] directly with zero local reimplementation. On desktop
//! hosts, durable file operations and `0600` private permissions reuse
//! `byok_platform::directory::Directory`.

#![forbid(unsafe_code)]

pub mod client;
pub mod contract;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod fence;
pub mod framing;
pub mod lan_direct;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod listener;
pub mod phones;
pub mod rate_limit;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod relay_host;
mod rng;
pub mod sanitize;
pub mod scheduler;

pub use byok_wire::direct_channel::{
    DEFAULT_MAX_FRAMES_PER_KEY, HostIdentity, HostKeyId, HostKeys, MAX_PLAINTEXT_BYTES,
    MAX_WIRE_FRAME_BYTES, PairedHost, PairingSecret, PhoneId, PhoneKeys, QrPayload, SessionId,
};
pub use byok_wire::hpke::{P256PrivateKey, P256PublicKey};
pub use client::{
    ActiveTransportRoute, ClientError, PhoneClient, PhoneConnection, PhoneConnectionOptions,
    PhoneInbound, RemoteEndpoint, StoredPhonePairing, connect_managed,
    connect_managed_with_options, generate_phone_keypair, pair_with_host, resolve_paired_endpoint,
    resolve_pairing_endpoint,
};
pub use contract::{
    MOBILE_REMOTE_PAIR_PATH, MOBILE_REMOTE_WS_PATH, MethodRefusal, PHONE_REMOTE_METHODS,
    PhoneRemoteMethod, validate_phone_call,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use fence::{
    FenceError, PhoneCommitCoordinator, PhoneRevokedError, RevocationRecord, RevocationStore,
    SessionRegistration, SessionRevokeHook, revocations_path,
};
pub use framing::{
    DEFAULT_MAX_HEAD_BYTES, DEFAULT_MAX_PAIR_BODY_BYTES, RawHttpRequest, check_http_framing,
    validate_ws_upgrade_headers,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use lan_direct::discover_direct_routes;
pub use lan_direct::{
    DirectRoute, LanDirectConfig, RouteKind, classify_direct_ip, make_routes_frame,
    parse_manual_tailnet_addr, parse_routes_frame,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use listener::{
    ActivePairingView, InMemoryPhoneStore, ListenerConfig, ListenerError, MobileRemoteService,
    MobileRemoteView, PairedPhoneRecord, PairedPhoneStore, RemoteBridgeHandler, RemoteEventSender,
    RemotePortStore, RemoteRpcError, RemoteRpcResult, remote_port_path, validate_bind_addr,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use phones::{FilePhoneStore, PhoneStoreError, phones_path};
pub use phones::{HostKeyError, HostKeyMaterial};
pub use rate_limit::{
    MobileAdmissionLimiterOptions, MobileAdmissionLimiters, RateLimitResult, TokenBucketConfig,
    TokenBucketRateLimiter,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use relay_host::{
    AuthError, CLOSE_CODE_HOST_OFFLINE, CLOSE_CODE_HOST_RECONNECTED,
    CLOSE_CODE_RECONNECTED_SAME_INSTANCE, CLOSE_CODE_ROOM_FULL, CLOSE_CODE_SUPERSEDED,
    CLOSE_CODE_UNAUTHORIZED_HOST, CLOSE_REASON_HOST_OFFLINE, CLOSE_REASON_HOST_RECONNECTED,
    CLOSE_REASON_RECONNECTED_SAME_INSTANCE, CLOSE_REASON_ROOM_FULL, CLOSE_REASON_SUPERSEDED,
    CLOSE_REASON_UNAUTHORIZED_HOST, FrameKind, HOST_HELLO_MAX_CLOCK_SKEW_MS, HostHello, HostReady,
    HostToRelayMessage, PushWakeProvider, PushWakeTarget, RELAY_AUTH_DOMAIN,
    RELAY_PROTOCOL_VERSION, RelayConfig, RelayConnectionState, RelayError, RelayToHostMessage,
    VerifiedHost, build_host_hello, decode_base64url, encode_base64url, host_hello_signing_bytes,
    host_ws_url, is_valid_instance_id, relay_room_urls, room_url, sign_host_hello,
    validate_instance_id, verify_host_hello,
};
pub use sanitize::{
    contains_local_filesystem_path, redact_sensitive_text, sanitize_bridge_event,
    sanitize_call_result, sanitize_method_result,
};
pub use scheduler::{
    ChunkReassembler, DualPriorityScheduler, HEARTBEAT_INTERVAL, HEARTBEAT_TIMEOUT,
    HeartbeatTracker, MAX_CONCURRENT_CHUNKS, MAX_REASSEMBLED_BYTES, Priority, Reassembled,
    SCHEDULER_CHUNK_BYTES, SCHEDULER_WATERMARK_BYTES, SchedulerError, make_ping_frame,
    make_pong_frame, parse_ping_frame, parse_pong_frame, split_utf8_chunks,
};

/// Current Unix epoch time in milliseconds, clamped to `u64::MAX`.
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
