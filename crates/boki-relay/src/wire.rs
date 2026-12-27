//! What only this server says: its name, its address and its own HTTP answers. The protocol is
//! `byok-relay-wire`.

use byok_relay_wire::RELAY_PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};

/// Service identifier returned by `GET /healthz`.
pub const RELAY_SERVICE_NAME: &str = "boki-relay";
/// Default TCP bind address for the standalone `boki-relay` binary.
pub const DEFAULT_RELAY_BIND: &str = "0.0.0.0:8787";

/// Response body returned by `GET /healthz`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub service: String,
    pub version: u8,
}

impl HealthResponse {
    pub fn ok() -> Self {
        Self {
            ok: true,
            service: RELAY_SERVICE_NAME.to_owned(),
            version: RELAY_PROTOCOL_VERSION,
        }
    }
}

/// Standard JSON error payload returned by relay HTTP routes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}

impl ErrorBody {
    pub fn new(error: impl Into<String>) -> Self {
        Self {
            error: error.into(),
        }
    }
}
