//! Three strictly separated client identities preventing coalescing bugs, duplicate bubbles,
//! and guessed acknowledgements:
//!
//! 1. [`RequestKey`]: Idempotency key for an outbound send plus the 15s transport-interruption
//!    retry watchdog. Settled **solely** by an authoritative Host [`HostReceipt`].
//! 2. [`MessageKey`]: Stable owner message bubble key in `virtual_list` so two owner messages
//!    coalesced into a single `TurnId` BOTH remain visible without double-entry animation.
//! 3. [`TurnId`]: Execution turn identity owning `Live` progress steps, `todo_progress`,
//!    `Question`/`Card`, and `0..=1` head `PendingApproval`.

use nsh_core::prelude::SharedString;

/// Transport-interruption retry watchdog threshold (15 seconds).
pub const RETRY_WATCHDOG_MS: u64 = 15_000;

/// Idempotency key for a single outbound client request.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestKey(pub SharedString);

impl RequestKey {
    pub fn new(value: impl Into<SharedString>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Stable UI identity for one message bubble inside a virtualized chat list.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MessageKey(pub SharedString);

impl MessageKey {
    pub fn new(value: impl Into<SharedString>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Execution turn identity returned by the Host inside [`ReceiptReply::Turn`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TurnId(pub SharedString);

impl TurnId {
    pub fn new(value: impl Into<SharedString>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Authoritative Host settlement outcome for an outbound [`RequestKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiptReply {
    /// Accepted into execution turn `TurnId` (may coalesce multiple `RequestKey`s).
    Turn(TurnId),
    /// Explicitly rejected by the Host.
    Rejected { reason: SharedString },
}

/// Authoritative Host receipt settling a [`PendingRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostReceipt {
    pub request_key: RequestKey,
    pub reply: ReceiptReply,
}

/// Lifecycle state of an outbound client request prior to or after Host receipt settlement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingRequestStatus {
    InFlight,
    Retrying,
    Settled(TurnId),
    Rejected { reason: SharedString },
}

/// Tracked outbound send awaiting an authoritative [`HostReceipt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRequest {
    pub request_key: RequestKey,
    pub message_key: MessageKey,
    pub thread_id: SharedString,
    pub text: SharedString,
    pub submitted_at_ms: u64,
    pub last_attempt_ms: u64,
    pub retry_count: u32,
    pub status: PendingRequestStatus,
}
