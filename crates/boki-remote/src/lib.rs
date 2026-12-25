//! Mobile remote control boundary for Boki Desktop & Mobile (Rust port and hardening of
//! `byok-sdk` `ADR-0079`, without vendor relay / LAN Direct / APNs-FCM push).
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
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod listener;
pub mod rate_limit;
mod rng;
pub mod sanitize;

pub use byok_wire::direct_channel::{
    DEFAULT_MAX_FRAMES_PER_KEY, HostIdentity, HostKeyId, HostKeys, MAX_PLAINTEXT_BYTES,
    MAX_WIRE_FRAME_BYTES, PairedHost, PairingSecret, PhoneId, PhoneKeys, QrPayload, SessionId,
};
pub use byok_wire::hpke::{P256PrivateKey, P256PublicKey};
pub use client::{
    ClientError, PhoneClient, PhoneConnection, PhoneInbound, RemoteEndpoint, StoredPhonePairing,
    connect_managed, generate_phone_keypair, pair_with_host, resolve_paired_endpoint,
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
pub use listener::{
    ActivePairingView, InMemoryPhoneStore, ListenerConfig, ListenerError, MobileRemoteService,
    MobileRemoteView, PairedPhoneRecord, PairedPhoneStore, RemoteBridgeHandler, RemoteEventSender,
    RemotePortStore, RemoteRpcError, RemoteRpcResult, remote_port_path, validate_bind_addr,
};
pub use rate_limit::{
    MobileAdmissionLimiterOptions, MobileAdmissionLimiters, RateLimitResult, TokenBucketConfig,
    TokenBucketRateLimiter,
};
pub use sanitize::{
    contains_local_filesystem_path, redact_sensitive_text, sanitize_bridge_event,
    sanitize_call_result, sanitize_method_result,
};

/// Current Unix epoch time in milliseconds, clamped to `u64::MAX`.
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
