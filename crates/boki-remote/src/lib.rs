//! What a paired phone may ask of Boki, and what it sees. The pairing, the encrypted sessions and the
//! ways in are `byok-remote`.

#![forbid(unsafe_code)]

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod bridge;
pub mod contract;
pub mod sanitize;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use bridge::{BokiPhones, RemoteBridgeHandler, RemoteRpcError, RemoteRpcResult};
pub use contract::{MethodRefusal, PHONE_REMOTE_METHODS, PhoneRemoteMethod, validate_phone_call};
pub use sanitize::{
    contains_local_filesystem_path, redact_sensitive_text, sanitize_bridge_event,
    sanitize_call_result, sanitize_method_result,
};
