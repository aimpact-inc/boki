//! Pure-Rust zero-knowledge WebSocket relay for Boki.
//!
//! This crate never links `direct_channel` decryption, AES-GCM, or HPKE primitives: it forwards
//! pairing payloads and encrypted WebSocket frames opaquely inside rooms keyed by
//! `SHA-256(b"byok-direct-host-key-id-v1\n" || host_sign_65 || host_kem_65)`. The protocol is
//! `byok-relay-wire`, which depends on none of them either.

#![forbid(unsafe_code)]

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod server;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod wake;
pub mod wire;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use server::{RelayServer, RelayShutdownHandle};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use wake::{
    MemoryWakeRecorder, NoopWakeAdapter, PushWakeAdapter, PushWakeEvent, PushWakeReason, WakeError,
    WebhookWakeAdapter,
};
pub use wire::{DEFAULT_RELAY_BIND, ErrorBody, HealthResponse, RELAY_SERVICE_NAME};

/// Current Unix epoch time in milliseconds, clamped to `u64::MAX`.
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
