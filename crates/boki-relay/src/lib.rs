//! Pure-Rust zero-knowledge WebSocket relay and P5 wire contract for Boki.
//!
//! This crate never links `direct_channel` decryption, AES-GCM, or HPKE primitives: it forwards
//! pairing payloads and encrypted WebSocket frames opaquely inside rooms keyed by
//! `SHA-256(b"byok-direct-host-key-id-v1\n" || host_sign_65 || host_kem_65)`.
//!
//! With `default-features = false`, only the pure wire types, URL helpers, and P-256 `HostHello`
//! signer/verifier are compiled so desktop and mobile clients share the exact contract without
//! pulling in server runtime dependencies.

#![forbid(unsafe_code)]

pub mod auth;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod server;
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub mod wake;
pub mod wire;

pub use auth::{
    AuthError, VerifiedHost, host_hello_signing_bytes, sign_host_hello, verify_host_hello,
};
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub use server::{RelayServer, RelayShutdownHandle};
#[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
pub use wake::{
    MemoryWakeRecorder, NoopWakeAdapter, PushWakeAdapter, PushWakeEvent, PushWakeReason, WakeError,
    WebhookWakeAdapter,
};
pub use wire::{
    CLOSE_CODE_HOST_OFFLINE, CLOSE_CODE_HOST_RECONNECTED, CLOSE_CODE_RECONNECTED_SAME_INSTANCE,
    CLOSE_CODE_ROOM_FULL, CLOSE_CODE_SUPERSEDED, CLOSE_CODE_UNAUTHORIZED_HOST,
    CLOSE_REASON_HOST_OFFLINE, CLOSE_REASON_HOST_RECONNECTED,
    CLOSE_REASON_RECONNECTED_SAME_INSTANCE, CLOSE_REASON_ROOM_FULL, CLOSE_REASON_SUPERSEDED,
    CLOSE_REASON_UNAUTHORIZED_HOST, DEFAULT_RELAY_BIND, ErrorBody, FrameKind,
    HOST_HELLO_MAX_CLOCK_SKEW_MS, HOST_HELLO_TIMEOUT_SECS, HOST_KEY_ID_DOMAIN,
    HOST_KEY_ID_ENCODED_LEN, HealthResponse, HostHello, HostReady, HostToRelayMessage,
    MAX_INSTANCE_ID_LEN, MAX_PAIR_BODY_BYTES, MAX_PHONES_PER_ROOM, PAIR_REQUEST_TIMEOUT_SECS,
    PushWakeProvider, PushWakeTarget, RELAY_AUTH_DOMAIN, RELAY_PROTOCOL_VERSION,
    RELAY_SERVICE_NAME, RelayToHostMessage, WireError, compute_host_key_id, decode_base64url,
    encode_base64url, host_ws_url, room_url, validate_host_key_id, validate_instance_id,
    validate_wake_target,
};

/// Current Unix epoch time in milliseconds, clamped to `u64::MAX`.
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
