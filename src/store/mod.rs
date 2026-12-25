//! Shared reactive client store owning private signals and enforcing Boki's invariants:
//!
//! - Three-identity separation (`RequestKey`, `MessageKey`, `TurnId`).
//! - `Receipt`-only settlement (never guesses from `Views`).
//! - 15s transport-interruption retry watchdog reusing the original `RequestKey`.
//! - `Reply::Turn` coalescing keeps every owner bubble visible under its stable `MessageKey`.
//! - `0..=1` head `PendingApproval` per active `TurnId` with explicit actor/target/impact.
//! - `MaintenanceLock` 3-state handover guard.
//! - Mobile foreground authoritative reconciliation gating mutating actions.
//! - Desktop-only `RemoteApprover` `AlwaysAllow` policy mutation.

pub mod identities;
pub mod types;

use std::collections::HashMap;
use std::rc::Rc;

use nsh_core::prelude::*;

pub use identities::{
    HostReceipt, MessageKey, PendingRequest, PendingRequestStatus, RETRY_WATCHDOG_MS, ReceiptReply,
    RequestKey, TurnId,
};
pub use types::{
    AccountRecord, ApprovalChoice, ApprovalTier, DesktopTab, LiveStep, MaintenanceLockState,
    McpAllowlistEntry, McpServerRecord, MessageAuthor, MessageItem, MobileConnectionState,
    MobileScreen, NeedsYouReason, PairedPhone, PairingInfo, PendingApproval, PluginRecord,
    ProviderKeyState, ProviderRecord, RelayUiState, SkillRecord, ThreadKind, ThreadStatus,
    ThreadSummary, TodoItem,
};

/// Engine-thread backend trait decoupling [`BokiStore`] from desktop Host IPC and mobile remote
/// WebSocket transport.
pub trait StoreBackend: 'static {
    fn select_thread(&self, _thread_id: &str) {}

    fn send_owner_message(
        &self,
        _thread_id: &str,
        _body: &str,
        _now_ms: u64,
        _from_mobile: bool,
    ) -> Result<(RequestKey, MessageKey), SharedString> {
        Err("Messaging backend unavailable".into())
    }

    fn decide_approval(
        &self,
        _thread_id: &str,
        _approval_id: &str,
        _choice_id: &str,
        _from_mobile: bool,
    ) -> Result<(), SharedString> {
        Err("Approval backend unavailable".into())
    }

    fn set_remote_listener_enabled(&self, _enabled: bool) {}

    fn set_remote_tunnel_url(&self, _url: SharedString) {}

    fn set_relay_url(&self, _url: SharedString) {}

    fn set_relay_enabled(&self, _enabled: bool) {}

    fn resume_relay(&self) {}

    fn set_lan_direct_enabled(&self, _enabled: bool) {}

    fn set_manual_tailnet_addr(&self, _addr: SharedString) {}

    fn mint_new_pairing_qr(&self) -> Result<(), SharedString> {
        Err("Remote listener unavailable".into())
    }

    fn revoke_phone(&self, _phone_id: &str) {}

    fn set_account_paused(&self, _runtime: &str, _id: &str, _paused: bool) {}

    fn delete_account(&self, _runtime: &str, _id: &str) {}

    fn save_provider(&self, _name: &str, _base_url: &str, _model: &str, _api_key: &str) {}

    fn remove_provider(&self, _name: &str) {}

    fn pin_skill(&self, _id: &str, _path: &str) {}

    fn remove_skill(&self, _id: &str) {}

    fn install_plugin(&self, _path: &str) {}

    fn remove_plugin(&self, _name: &str) {}

    fn add_remote_mcp(&self, _name: &str, _url: &str, _bearer_token: Option<&str>) {}

    fn remove_remote_mcp(&self, _name: &str) {}

    fn allow_mcp_tool(&self, _server_url: &str, _tool_name: &str) {}

    fn revoke_mcp_tool(&self, _server_url: &str, _tool_name: &str) {}

    fn pair_mobile(&self, _tunnel_url: &str, _qr_uri: &str) -> Result<(), SharedString> {
        Err("Mobile transport unavailable".into())
    }

    fn request_mobile_sync(&self) {}

    fn unpair_mobile(&self) {}
}

/// Plain Rust state snapshot driving both the reactive UI store and headless unit tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BokiState {
    pub desktop_tab: DesktopTab,
    pub mobile_screen: MobileScreen,
    pub active_thread_id: SharedString,
    pub threads: Vec<ThreadSummary>,
    pub messages: Vec<MessageItem>,
    pub pending_requests: Vec<PendingRequest>,
    pub live_steps: Vec<LiveStep>,
    pub todos_by_turn: HashMap<TurnId, Vec<TodoItem>>,
    pub pending_approvals: HashMap<SharedString, PendingApproval>,
    pub approval_in_flight: Option<SharedString>,
    pub maintenance_lock: MaintenanceLockState,
    pub host_port_count: u16,
    pub tray_ready: bool,
    pub accounts: Vec<AccountRecord>,
    pub providers: Vec<ProviderRecord>,
    pub skills: Vec<SkillRecord>,
    pub plugins: Vec<PluginRecord>,
    pub mcp_servers: Vec<McpServerRecord>,
    pub mcp_allowlist: Vec<McpAllowlistEntry>,
    pub pairing: PairingInfo,
    pub relay_url: SharedString,
    pub relay_enabled: bool,
    pub relay_state: RelayUiState,
    pub lan_direct_enabled: bool,
    pub manual_tailnet_addr: SharedString,
    pub discovered_routes: Vec<SharedString>,
    pub paired_phones: Vec<PairedPhone>,
    pub mobile_connection: MobileConnectionState,
    pub mobile_route_label: Option<SharedString>,
    pub has_saved_mobile_pairing: bool,
    pub mobile_tunnel_url: SharedString,
    pub mobile_pairing_code: SharedString,
    pub last_notice: Option<SharedString>,
    pub next_seq: u64,
}

impl Default for BokiState {
    fn default() -> Self {
        let main_id = SharedString::from("thread-main");
        let task_review_id = SharedString::from("thread-review-1");
        let task_wait_id = SharedString::from("thread-wait-1");
        let active_turn = TurnId::new("turn-101");

        let mut todos_by_turn = HashMap::new();
        todos_by_turn.insert(
            active_turn.clone(),
            vec![
                TodoItem {
                    id: "todo-1".into(),
                    label: "Inspect workspace status".into(),
                    done: true,
                },
                TodoItem {
                    id: "todo-2".into(),
                    label: "Await ToolGate approval".into(),
                    done: false,
                },
            ],
        );

        let mut pending_approvals = HashMap::new();
        pending_approvals.insert(
            main_id.clone(),
            PendingApproval {
                approval_id: "appr-1".into(),
                attempt_id: "att-101".into(),
                turn_id: active_turn.clone(),
                tier: ApprovalTier::ToolGate,
                reason: NeedsYouReason::ToolApproval,
                actor: "Boki Main".into(),
                target: "Gateway MCP · calendar.create_event".into(),
                impact: "Creates one calendar event for tomorrow at 09:00.".into(),
                tool_name: Some("calendar.create_event".into()),
                choices: vec![
                    ApprovalChoice {
                        id: "approve-once".into(),
                        label: "Approve once".into(),
                        approve: true,
                        desktop_only: false,
                    },
                    ApprovalChoice {
                        id: "reject".into(),
                        label: "Reject".into(),
                        approve: false,
                        desktop_only: false,
                    },
                    ApprovalChoice {
                        id: "always-allow".into(),
                        label: "Always allow (Desktop)".into(),
                        approve: true,
                        desktop_only: true,
                    },
                ],
                allow_always_on_desktop: true,
            },
        );

        Self {
            desktop_tab: DesktopTab::Chat,
            mobile_screen: MobileScreen::Pairing,
            active_thread_id: main_id.clone(),
            threads: vec![
                ThreadSummary {
                    id: main_id.clone(),
                    title: "Main".into(),
                    subtitle: "Tool approval required".into(),
                    kind: ThreadKind::Main,
                    status: ThreadStatus::NeedsYou,
                    needs_you_reason: Some(NeedsYouReason::ToolApproval),
                    review_seq: 0,
                    unread: false,
                    active_turn_id: Some(active_turn.clone()),
                    runtime_label: "pi".into(),
                    tool_gate_supported: true,
                },
                ThreadSummary {
                    id: task_review_id.clone(),
                    title: "Release notes draft".into(),
                    subtitle: "Draft ready to inspect".into(),
                    kind: ThreadKind::Task,
                    status: ThreadStatus::ReadyForReview,
                    needs_you_reason: None,
                    review_seq: 3,
                    unread: true,
                    active_turn_id: None,
                    runtime_label: "pi".into(),
                    tool_gate_supported: true,
                },
                ThreadSummary {
                    id: task_wait_id,
                    title: "CI monitor".into(),
                    subtitle: "Queued behind delegated task".into(),
                    kind: ThreadKind::Task,
                    status: ThreadStatus::Waiting,
                    needs_you_reason: None,
                    review_seq: 0,
                    unread: false,
                    active_turn_id: None,
                    runtime_label: "codex".into(),
                    tool_gate_supported: false,
                },
            ],
            messages: vec![
                MessageItem {
                    key: MessageKey::new("msg-seed-1"),
                    thread_id: main_id.clone(),
                    request_key: Some(RequestKey::new("req-seed-1")),
                    turn_id: Some(active_turn.clone()),
                    author: MessageAuthor::Owner,
                    text: "Schedule tomorrow's standup review at 09:00.".into(),
                    delivery_note: None,
                    entry_animated: true,
                    coalesced: false,
                },
                MessageItem {
                    key: MessageKey::new("msg-seed-2"),
                    thread_id: main_id.clone(),
                    request_key: None,
                    turn_id: Some(active_turn.clone()),
                    author: MessageAuthor::Assistant,
                    text: "I prepared the calendar request and paused at ToolGate for your decision.".into(),
                    delivery_note: None,
                    entry_animated: true,
                    coalesced: false,
                },
                MessageItem {
                    key: MessageKey::new("msg-review-1"),
                    thread_id: task_review_id,
                    request_key: None,
                    turn_id: None,
                    author: MessageAuthor::Assistant,
                    text: "Drafted release notes summary. Review when ready; nothing is auto-accepted.".into(),
                    delivery_note: None,
                    entry_animated: true,
                    coalesced: false,
                },
            ],
            pending_requests: Vec::new(),
            live_steps: vec![LiveStep {
                seq: 1,
                turn_id: active_turn,
                summary: "Paused at ToolGate".into(),
                detail: Some("Waiting for explicit single-shot decision.".into()),
            }],
            todos_by_turn,
            pending_approvals,
            approval_in_flight: None,
            maintenance_lock: MaintenanceLockState::Unlocked,
            host_port_count: 0,
            tray_ready: true,
            accounts: vec![AccountRecord {
                id: "acct-personal".into(),
                runtime: "personal-host".into(),
                display_name: "Personal Host".into(),
                active: true,
                paused: false,
                is_default: true,
                host_state: "In-process · 0 TCP ports".into(),
            }],
            providers: vec![
                ProviderRecord {
                    id: "prov-primary".into(),
                    name: "Primary Provider".into(),
                    protocol: "openai-chat".into(),
                    base_url: "https://api.openai.com/v1".into(),
                    model: "default".into(),
                    key_state: ProviderKeyState::Stored,
                    enabled: true,
                    model_hint: "Configured in Personal Host".into(),
                },
                ProviderRecord {
                    id: "prov-backup".into(),
                    name: "Backup Provider".into(),
                    protocol: "openai-chat".into(),
                    base_url: "https://api.openai.com/v1".into(),
                    model: "backup".into(),
                    key_state: ProviderKeyState::Missing,
                    enabled: false,
                    model_hint: "Disabled".into(),
                },
            ],
            skills: vec![SkillRecord {
                id: "skill-summary".into(),
                name: "Daily Summary".into(),
                description: "Local summary skill".into(),
                files: 1,
                digest: "".into(),
                enabled: true,
                scope: "Local workspace".into(),
            }],
            plugins: vec![PluginRecord {
                id: "plugin-calendar".into(),
                name: "Calendar Connector".into(),
                enabled: true,
                version: "0.1.0".into(),
                skill_count: 1,
                mcp_count: 1,
                diagnostics: Vec::new(),
            }],
            mcp_servers: vec![McpServerRecord {
                id: "mcp-gateway".into(),
                name: "Gateway MCP".into(),
                url: "https://gateway.example/mcp".into(),
                auth_summary: "none".into(),
                has_secret: false,
                enabled: true,
                always_allow_desktop_only: false,
                transport_note: "ToolGate enforced".into(),
            }],
            mcp_allowlist: Vec::new(),
            pairing: PairingInfo {
                listener_enabled: false,
                bind_addr: "127.0.0.1:0".into(),
                tunnel_url: "".into(),
                pairing_uri: None,
                qr_expires_in_secs: 0,
                rate_limited_count: 0,
            },
            relay_url: "".into(),
            relay_enabled: false,
            relay_state: RelayUiState::Disabled,
            lan_direct_enabled: false,
            manual_tailnet_addr: "".into(),
            discovered_routes: Vec::new(),
            paired_phones: Vec::new(),
            mobile_connection: MobileConnectionState::Unpaired,
            mobile_route_label: None,
            has_saved_mobile_pairing: false,
            mobile_tunnel_url: "".into(),
            mobile_pairing_code: "".into(),
            last_notice: None,
            next_seq: 1,
        }
    }
}

impl BokiState {
    /// Empty initial state for Desktop while `PersonalHostBridge` opens and hydrates from SQLite
    /// and `DeviceRoot`.
    pub fn new_desktop_initializing() -> Self {
        Self {
            threads: Vec::new(),
            messages: Vec::new(),
            live_steps: Vec::new(),
            todos_by_turn: HashMap::new(),
            pending_approvals: HashMap::new(),
            approval_in_flight: None,
            accounts: Vec::new(),
            providers: Vec::new(),
            skills: Vec::new(),
            plugins: Vec::new(),
            mcp_servers: Vec::new(),
            mcp_allowlist: Vec::new(),
            tray_ready: false,
            host_port_count: 0,
            ..Self::default()
        }
    }

    /// Empty initial state for an unpaired Mobile client before any Host pairing completes.
    pub fn new_mobile_unpaired() -> Self {
        Self {
            active_thread_id: SharedString::default(),
            threads: Vec::new(),
            messages: Vec::new(),
            live_steps: Vec::new(),
            todos_by_turn: HashMap::new(),
            pending_approvals: HashMap::new(),
            approval_in_flight: None,
            accounts: Vec::new(),
            providers: Vec::new(),
            skills: Vec::new(),
            plugins: Vec::new(),
            mcp_servers: Vec::new(),
            mcp_allowlist: Vec::new(),
            paired_phones: Vec::new(),
            mobile_screen: MobileScreen::Pairing,
            mobile_connection: MobileConnectionState::Unpaired,
            has_saved_mobile_pairing: false,
            tray_ready: false,
            host_port_count: 0,
            ..Self::default()
        }
    }

    fn alloc_id(&mut self, prefix: &str) -> SharedString {
        let seq = self.next_seq;
        self.next_seq += 1;
        SharedString::from(format!("{prefix}-{seq}"))
    }

    /// Selects a thread without auto-marking `ready-for-review` read/accepted/closed.
    pub fn select_thread(&mut self, thread_id: &str) {
        if self.threads.iter().any(|t| t.id.as_ref() == thread_id) {
            self.active_thread_id = SharedString::from(thread_id.to_owned());
        }
    }

    /// Sends an owner message allocating distinct [`RequestKey`] and [`MessageKey`].
    ///
    /// Blocked while [`MaintenanceLockState::blocks_mutations`] is `true` or on mobile while
    /// [`MobileConnectionState::actions_enabled`] is `false`.
    pub fn send_owner_message(
        &mut self,
        thread_id: &str,
        body: &str,
        now_ms: u64,
        from_mobile: bool,
    ) -> Result<(RequestKey, MessageKey), &'static str> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err("empty message");
        }
        if self.maintenance_lock.blocks_mutations() {
            return Err("maintenance lock active");
        }
        if from_mobile && !self.mobile_connection.actions_enabled() {
            return Err("mobile host state not reconciled");
        }

        let request_key = RequestKey(self.alloc_id("req"));
        let message_key = MessageKey(self.alloc_id("msg"));
        let thread = SharedString::from(thread_id.to_owned());
        let text = SharedString::from(trimmed.to_owned());

        self.messages.push(MessageItem {
            key: message_key.clone(),
            thread_id: thread.clone(),
            request_key: Some(request_key.clone()),
            turn_id: None,
            author: MessageAuthor::Owner,
            text: text.clone(),
            delivery_note: Some("Awaiting receipt".into()),
            entry_animated: false,
            coalesced: false,
        });
        self.pending_requests.push(PendingRequest {
            request_key: request_key.clone(),
            message_key: message_key.clone(),
            thread_id: thread,
            text,
            submitted_at_ms: now_ms,
            last_attempt_ms: now_ms,
            retry_count: 0,
            status: PendingRequestStatus::InFlight,
        });
        Ok((request_key, message_key))
    }

    /// Runs the 15s transport-interruption retry watchdog. Reuses the original [`RequestKey`] and
    /// NEVER guesses settlement from `Views`.
    pub fn tick_watchdog(&mut self, now_ms: u64) -> Vec<RequestKey> {
        let mut to_retry = Vec::new();
        for req in &mut self.pending_requests {
            let awaiting = matches!(
                req.status,
                PendingRequestStatus::InFlight | PendingRequestStatus::Retrying
            );
            if awaiting && now_ms.saturating_sub(req.last_attempt_ms) >= RETRY_WATCHDOG_MS {
                req.last_attempt_ms = now_ms;
                req.retry_count += 1;
                req.status = PendingRequestStatus::Retrying;
                to_retry.push(req.request_key.clone());
                if let Some(msg) = self.messages.iter_mut().find(|m| m.key == req.message_key) {
                    msg.delivery_note = Some(SharedString::from(format!(
                        "Retrying {} (#{})",
                        req.request_key.as_str(),
                        req.retry_count
                    )));
                }
            }
        }
        to_retry
    }

    /// Applies an authoritative Host [`HostReceipt`].
    ///
    /// When two distinct [`RequestKey`]s settle to the SAME [`TurnId`] (`Reply::Turn` coalescing),
    /// BOTH owner bubbles remain visible with their stable [`MessageKey`]s and `entry_animated`
    /// stays set once without re-creating or collapsing either bubble.
    pub fn apply_receipt(&mut self, receipt: HostReceipt) -> bool {
        let Some(req_idx) = self
            .pending_requests
            .iter()
            .position(|r| r.request_key == receipt.request_key)
        else {
            return false;
        };
        let message_key = self.pending_requests[req_idx].message_key.clone();
        let thread_id = self.pending_requests[req_idx].thread_id.clone();

        match receipt.reply {
            ReceiptReply::Turn(turn_id) => {
                let already_has_turn = self.messages.iter().any(|m| {
                    m.turn_id.as_ref() == Some(&turn_id) && m.author == MessageAuthor::Owner
                });
                self.pending_requests[req_idx].status =
                    PendingRequestStatus::Settled(turn_id.clone());
                if let Some(msg) = self.messages.iter_mut().find(|m| m.key == message_key) {
                    msg.turn_id = Some(turn_id.clone());
                    msg.coalesced = already_has_turn;
                    msg.delivery_note = Some(if already_has_turn {
                        SharedString::from(format!("Coalesced into {}", turn_id.as_str()))
                    } else {
                        SharedString::from(format!("Turn {}", turn_id.as_str()))
                    });
                }
                if let Some(thread) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    thread.active_turn_id = Some(turn_id);
                }
            }
            ReceiptReply::Rejected { reason } => {
                self.pending_requests[req_idx].status = PendingRequestStatus::Rejected {
                    reason: reason.clone(),
                };
                if let Some(msg) = self.messages.iter_mut().find(|m| m.key == message_key) {
                    msg.delivery_note = Some(SharedString::from(format!("Rejected: {reason}")));
                }
            }
        }
        true
    }

    /// Resolves a `0..=1` head approval. `AlwaysAllow` is strictly forbidden from mobile.
    pub fn decide_approval(
        &mut self,
        thread_id: &str,
        approval_id: &str,
        choice_id: &str,
        from_mobile: bool,
    ) -> Result<(), &'static str> {
        if self.maintenance_lock.blocks_mutations() {
            return Err("maintenance lock active");
        }
        if from_mobile && !self.mobile_connection.actions_enabled() {
            return Err("mobile host state not reconciled");
        }
        let Some(approval) = self.pending_approvals.get(thread_id) else {
            return Err("no pending approval");
        };
        if approval.approval_id.as_ref() != approval_id {
            return Err("stale approval id");
        }
        let Some(choice) = approval.choices.iter().find(|c| c.id.as_ref() == choice_id) else {
            return Err("unknown approval choice");
        };
        if from_mobile && choice.desktop_only {
            return Err("AlwaysAllow is desktop-only");
        }

        let actor = approval.actor.clone();
        let target = approval.target.clone();
        let label = choice.label.clone();
        let turn_id = approval.turn_id.clone();
        let approved = choice.approve;
        let desktop_only = choice.desktop_only;

        self.pending_approvals.remove(thread_id);
        if desktop_only && let Some(mcp) = self.mcp_servers.iter_mut().find(|m| m.enabled) {
            mcp.always_allow_desktop_only = true;
        }
        if let Some(thread) = self.threads.iter_mut().find(|t| t.id.as_ref() == thread_id) {
            thread.status = if approved {
                ThreadStatus::Working
            } else {
                ThreadStatus::Idle
            };
            thread.needs_you_reason = None;
            thread.subtitle = if approved {
                "Executing approved step".into()
            } else {
                "Rejected by owner".into()
            };
        }
        let key = MessageKey(self.alloc_id("msg"));
        self.messages.push(MessageItem {
            key,
            thread_id: SharedString::from(thread_id.to_owned()),
            request_key: None,
            turn_id: Some(turn_id),
            author: MessageAuthor::System,
            text: SharedString::from(format!("{actor} · {target} -> {label}")),
            delivery_note: None,
            entry_animated: false,
            coalesced: false,
        });
        Ok(())
    }

    /// Toggles desktop opt-in Mobile Remote loopback listener (default OFF = 0 TCP ports).
    pub fn set_remote_listener_enabled(&mut self, enabled: bool) {
        self.pairing.listener_enabled = enabled;
        self.host_port_count = u16::from(enabled) + u16::from(self.lan_direct_enabled);
        if enabled {
            self.last_notice = Some("Starting loopback listener on 127.0.0.1".into());
        } else {
            self.pairing.bind_addr = "127.0.0.1:0".into();
            if !self.relay_enabled {
                self.pairing.pairing_uri = None;
                self.pairing.qr_expires_in_secs = 0;
            }
            self.last_notice = Some(if self.host_port_count == 0 {
                "Mobile Remote disabled (0 TCP ports)".into()
            } else {
                "Loopback listener disabled".into()
            });
        }
    }

    /// Revokes a paired phone immediately (desktop-only action wired to `PhoneCommitCoordinator`).
    pub fn revoke_phone(&mut self, phone_id: &str) {
        if let Some(phone) = self
            .paired_phones
            .iter_mut()
            .find(|p| p.phone_id.as_ref() == phone_id)
        {
            phone.revoked = true;
            phone.last_seen = "Revoked".into();
            self.last_notice = Some(SharedString::from(format!(
                "Revoked {phone_id} outside snapshot dir"
            )));
        }
    }

    /// Begins mobile foreground authoritative reconciliation — disables all action buttons until
    /// [`Self::finish_foreground_reconcile`] completes.
    pub fn begin_foreground_reconcile(&mut self) {
        self.mobile_connection = MobileConnectionState::Reconciling;
    }

    /// Completes mobile foreground authoritative reconciliation with refreshed Host state.
    pub fn finish_foreground_reconcile(&mut self) {
        if self.mobile_connection == MobileConnectionState::Reconciling {
            self.mobile_connection = MobileConnectionState::Ready;
        }
    }

    /// Marks the active message list entries as having played their single entry animation so
    /// subsequent updates or coalesced turns never replay entry motion.
    pub fn mark_message_animated(&mut self, key: &MessageKey) {
        if let Some(msg) = self.messages.iter_mut().find(|m| m.key == *key) {
            msg.entry_animated = true;
        }
    }
}

/// Reactive `Copy` store handle backed by private signals.
#[derive(Clone, Copy)]
pub struct BokiStore {
    state: Signal<BokiState>,
    backend: Stored<Option<Rc<dyn StoreBackend>>>,
}

impl Default for BokiStore {
    fn default() -> Self {
        Self::new()
    }
}

impl BokiStore {
    pub fn new() -> Self {
        Self::new_with_state(BokiState::default())
    }

    pub fn new_with_state(initial: BokiState) -> Self {
        Self {
            state: signal(initial),
            backend: stored(None),
        }
    }

    pub fn attach_backend(&self, backend: Rc<dyn StoreBackend>) {
        self.backend.replace(Some(backend));
    }

    pub fn read<R>(&self, f: impl FnOnce(&BokiState) -> R) -> R {
        self.state.with(f)
    }

    pub fn read_untracked<R>(&self, f: impl FnOnce(&BokiState) -> R) -> R {
        self.state.with_untracked(f)
    }

    pub fn update(&self, f: impl FnOnce(&mut BokiState)) {
        self.state.update(f);
    }

    pub fn set_desktop_tab(&self, tab: DesktopTab) {
        self.state.update(|s| s.desktop_tab = tab);
    }

    pub fn set_mobile_screen(&self, screen: MobileScreen) {
        self.state.update(|s| s.mobile_screen = screen);
    }

    pub fn select_thread(&self, thread_id: &str) {
        self.state.update(|s| s.select_thread(thread_id));
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.select_thread(thread_id);
        }
    }

    pub fn send_owner_message(
        &self,
        thread_id: &str,
        body: &str,
        now_ms: u64,
        from_mobile: bool,
    ) -> Result<(RequestKey, MessageKey), SharedString> {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            return backend.send_owner_message(thread_id, body, now_ms, from_mobile);
        }
        let mut out = Err(SharedString::from("not run"));
        self.state.update(|s| {
            out = s
                .send_owner_message(thread_id, body, now_ms, from_mobile)
                .map_err(SharedString::from);
        });
        out
    }

    pub fn tick_watchdog(&self, now_ms: u64) -> Vec<RequestKey> {
        let mut retries = Vec::new();
        self.state.update(|s| retries = s.tick_watchdog(now_ms));
        retries
    }

    pub fn apply_receipt(&self, receipt: HostReceipt) -> bool {
        let mut matched = false;
        self.state.update(|s| matched = s.apply_receipt(receipt));
        matched
    }

    pub fn decide_approval(
        &self,
        thread_id: &str,
        approval_id: &str,
        choice_id: &str,
        from_mobile: bool,
    ) -> Result<(), SharedString> {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            return backend.decide_approval(thread_id, approval_id, choice_id, from_mobile);
        }
        let mut res = Err(SharedString::from("not run"));
        self.state.update(|s| {
            res = s
                .decide_approval(thread_id, approval_id, choice_id, from_mobile)
                .map_err(SharedString::from);
        });
        res
    }

    pub fn set_maintenance_lock(&self, next: MaintenanceLockState) {
        self.state.update(|s| s.maintenance_lock = next);
    }

    pub fn set_account_paused(&self, runtime: &str, id: &str, paused: bool) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.set_account_paused(runtime, id, paused);
        }
    }

    pub fn delete_account(&self, runtime: &str, id: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.delete_account(runtime, id);
        }
    }

    pub fn save_provider(&self, name: &str, base_url: &str, model: &str, api_key: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.save_provider(name, base_url, model, api_key);
        }
    }

    pub fn remove_provider(&self, name: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.remove_provider(name);
        }
    }

    pub fn pin_skill(&self, id: &str, path: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.pin_skill(id, path);
        }
    }

    pub fn remove_skill(&self, id: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.remove_skill(id);
        }
    }

    pub fn install_plugin(&self, path: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.install_plugin(path);
        }
    }

    pub fn remove_plugin(&self, name: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.remove_plugin(name);
        }
    }

    pub fn add_remote_mcp(&self, name: &str, url: &str, bearer_token: Option<&str>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.add_remote_mcp(name, url, bearer_token);
        }
    }

    pub fn remove_remote_mcp(&self, name: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.remove_remote_mcp(name);
        }
    }

    pub fn allow_mcp_tool(&self, server_url: &str, tool_name: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.allow_mcp_tool(server_url, tool_name);
        }
    }

    pub fn revoke_mcp_tool(&self, server_url: &str, tool_name: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.revoke_mcp_tool(server_url, tool_name);
        }
    }

    pub fn toggle_provider(&self, id: &str, enabled: bool) {
        self.state.update(|s| {
            if let Some(item) = s.providers.iter_mut().find(|p| p.id.as_ref() == id) {
                item.enabled = enabled;
            }
        });
    }

    pub fn toggle_skill(&self, id: &str, enabled: bool) {
        self.state.update(|s| {
            if let Some(item) = s.skills.iter_mut().find(|p| p.id.as_ref() == id) {
                item.enabled = enabled;
            }
        });
    }

    pub fn toggle_plugin(&self, id: &str, enabled: bool) {
        self.state.update(|s| {
            if let Some(item) = s.plugins.iter_mut().find(|p| p.id.as_ref() == id) {
                item.enabled = enabled;
            }
        });
    }

    pub fn toggle_mcp_always_allow(&self, id: &str, allowed: bool) {
        self.state.update(|s| {
            if let Some(item) = s.mcp_servers.iter_mut().find(|p| p.id.as_ref() == id) {
                item.always_allow_desktop_only = allowed;
            }
        });
    }

    pub fn set_remote_tunnel_url(&self, url: SharedString) {
        self.state.update(|s| s.pairing.tunnel_url = url.clone());
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.set_remote_tunnel_url(url);
        }
    }

    pub fn set_remote_listener_enabled(&self, enabled: bool) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.set_remote_listener_enabled(enabled);
            return;
        }
        self.state
            .update(|s| s.set_remote_listener_enabled(enabled));
    }

    pub fn set_relay_url(&self, url: SharedString) {
        self.state.update(|s| s.relay_url = url.clone());
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.set_relay_url(url);
        }
    }

    pub fn set_relay_enabled(&self, enabled: bool) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            self.state.update(|s| s.relay_enabled = enabled);
            backend.set_relay_enabled(enabled);
            return;
        }
        self.state.update(|s| {
            s.relay_enabled = enabled;
            s.relay_state = if enabled {
                RelayUiState::Connecting
            } else {
                RelayUiState::Disabled
            };
        });
    }

    pub fn resume_relay(&self) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.resume_relay();
        }
    }

    pub fn set_lan_direct_enabled(&self, enabled: bool) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            self.state.update(|s| s.lan_direct_enabled = enabled);
            backend.set_lan_direct_enabled(enabled);
            return;
        }
        self.state.update(|s| {
            s.lan_direct_enabled = enabled;
            s.host_port_count = u16::from(s.pairing.listener_enabled) + u16::from(enabled);
            if !enabled {
                s.discovered_routes.clear();
            }
        });
    }

    pub fn set_manual_tailnet_addr(&self, addr: SharedString) {
        self.state.update(|s| s.manual_tailnet_addr = addr.clone());
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.set_manual_tailnet_addr(addr);
        }
    }

    pub fn mint_new_pairing_qr(&self) -> Result<(), SharedString> {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            return backend.mint_new_pairing_qr();
        }
        Err("Remote listener unavailable".into())
    }

    pub fn revoke_phone(&self, phone_id: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.revoke_phone(phone_id);
            return;
        }
        self.state.update(|s| s.revoke_phone(phone_id));
    }

    pub fn set_mobile_tunnel_url(&self, url: SharedString) {
        self.state.update(|s| s.mobile_tunnel_url = url);
    }

    pub fn set_mobile_pairing_code(&self, code: SharedString) {
        self.state.update(|s| s.mobile_pairing_code = code);
    }

    pub fn pair_mobile(&self) -> Result<(), SharedString> {
        let (tunnel_url, qr_uri) = self
            .state
            .with_untracked(|s| (s.mobile_tunnel_url.clone(), s.mobile_pairing_code.clone()));
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            return backend.pair_mobile(&tunnel_url, &qr_uri);
        }
        Err("Mobile transport unavailable".into())
    }

    pub fn request_mobile_sync(&self) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.request_mobile_sync();
            return;
        }
        self.finish_foreground_reconcile();
    }

    pub fn unpair_mobile(&self) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.unpair_mobile();
            return;
        }
        self.state.update(|s| *s = BokiState::new_mobile_unpaired());
    }

    pub fn begin_foreground_reconcile(&self) {
        self.state.update(BokiState::begin_foreground_reconcile);
    }

    pub fn finish_foreground_reconcile(&self) {
        self.state.update(BokiState::finish_foreground_reconcile);
    }

    pub fn set_notice(&self, notice: Option<SharedString>) {
        self.state.update(|s| s.last_notice = notice);
    }
}

/// Reads the [`BokiStore`] provided by the app root (call during component build only).
pub fn boki_store() -> BokiStore {
    use_context::<BokiStore>().expect("App root provides BokiStore")
}
