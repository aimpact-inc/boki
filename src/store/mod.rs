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

/// Only appends or wholesale host projections change row membership. Receipts
/// mutate delivery state in place and never invalidate unrelated thread keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transcript {
    rows: Vec<MessageItem>,
    by_thread: HashMap<SharedString, ThreadIndex>,
}
pub type ThreadIndex = Rc<Vec<(usize, SharedString)>>;
impl std::ops::Deref for Transcript {
    type Target = [MessageItem];
    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}
impl Transcript {
    fn push(&mut self, item: MessageItem) {
        Rc::make_mut(self.by_thread.entry(item.thread_id.clone()).or_default())
            .push((self.rows.len(), item.key.0.clone()));
        self.rows.push(item)
    }
    pub fn index(&self, id: &SharedString) -> ThreadIndex {
        self.by_thread.get(id).cloned().unwrap_or_default()
    }
}
impl FromIterator<MessageItem> for Transcript {
    fn from_iter<T: IntoIterator<Item = MessageItem>>(items: T) -> Self {
        let mut this = Self::default();
        for item in items {
            this.push(item)
        }
        this
    }
}
impl From<Vec<MessageItem>> for Transcript {
    fn from(items: Vec<MessageItem>) -> Self {
        items.into_iter().collect()
    }
}
pub mod types;

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use nsh_core::prelude::*;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use crate::tasks::{Answer, TaskCommand, TaskDone, TaskQuery, TaskView};

pub use identities::{
    HostReceipt, MessageKey, PendingRequest, PendingRequestStatus, RETRY_WATCHDOG_MS, ReceiptReply,
    RequestKey, TurnId,
};
pub use types::{
    AccountLoginUiState, AccountRecord, AgentChoice, AgentModel, AgentState, ApprovalChoice,
    ApprovalTier, DesktopTab, HostStopped, LiveStep, LocalAgent, Lookup, MaintenanceLockState,
    McpAllowlistEntry, McpLook, McpOwner, McpProblem, McpServerRecord, McpState, McpTool,
    MemoryView, MessageAuthor, MessageItem, MobileConnectionState, MobileScreen, NeedsYouReason,
    PairedPhone, PairingInfo, PendingApproval, PluginRecord, ProviderAccess, ProviderDraft,
    ProviderKeyState, ProviderModel, ProviderPreset, ProviderRecord, ProviderRoute, RelayUiState,
    SkillRecord, StartHelp, ThreadKind, ThreadStatus, ThreadSummary, TodoItem,
};

/// Hears whether a change was made, or why not.
pub type Done = tokio::sync::oneshot::Sender<Result<(), String>>;

/// Hears where a bot finds the files it was given, or why it did not get them.
pub type KeptFiles = tokio::sync::oneshot::Sender<Result<Vec<String>, String>>;

/// Engine-thread backend trait decoupling [`BokiStore`] from desktop Host IPC and mobile remote
/// WebSocket transport.
pub trait StoreBackend: 'static {
    fn maintenance(&self, _next: MaintenanceLockState) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn messenger(&self, _app: byok_channels::chat::App, _cmd: crate::messenger::Command) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn wechat(&self, _command: crate::wechat::Command) {}
    fn set_suggestions(&self, _enabled: bool) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn connection(
        &self,
        _provider: crate::connectors::Provider,
        _action: crate::connectors::Action,
    ) {
    }
    fn check_update(&self) {}
    /// Starts this computer's part of Boki again after it stopped.
    fn start_again(&self) {}
    fn read_memory(&self, _bot: String, _query: String) {}
    /// Copies files to the bot of a thread; `kept` hears where the bot finds them.
    fn keep_files(&self, _thread: String, _files: Vec<PathBuf>, _kept: KeptFiles) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn board_action(&self, _action: crate::board::BoardAction) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn search_code_tasks(&self, _answer: Answer<Vec<crate::tasks::TaskSearchItem>>) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn project_remotes(&self, _folder: String, _answer: Answer<Vec<String>>) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn preview_project(
        &self,
        _folder: String,
        _remote: Option<String>,
        _target: Option<String>,
        _answer: Answer<crate::tasks::Project>,
    ) {
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn active_code_tasks(&self, _answer: Answer<Vec<crate::managed::Active>>) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn may_begin(&self, _answer: Answer<Option<crate::tasks::Switch>>) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn waiting_code_tasks(&self, _answer: Answer<Vec<crate::managed::Waiting>>) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn review_recovery(
        &self,
        _action: crate::managed::ReviewRecovery,
        _answer: Answer<Option<crate::managed::ReviewHandle>>,
    ) {
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn manage(
        &self,
        _task: String,
        _revision: u64,
        _action: crate::managed::Action,
        _answer: Answer<Option<crate::managed::Report>>,
    ) {
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn work(
        &self,
        _task: String,
        _action: crate::managed::WorkAction,
        _answer: Answer<crate::managed::Work>,
    ) {
    }
    #[cfg(target_os = "macos")]
    fn screenshot(
        &self,
        _task: String,
        _evidence: Option<String>,
        _original: bool,
        _answer: Answer<Option<crate::managed::Picture>>,
    ) {
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn check_output(&self, _task: String, _evidence: String, _answer: Answer<String>) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn project_rules(&self, _project: String, _answer: Answer<crate::tasks::StoredRules>) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn task_command(&self, _command: TaskCommand, _answer: Answer<TaskDone>) {}
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn tasks(&self, _query: TaskQuery, _answer: Answer<TaskView>) {}
    /// The owner has these chats in front of them.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn read_chats(&self, _threads: Vec<String>) {}
    fn shutdown(&self) -> Option<tokio::sync::oneshot::Receiver<()>> {
        None
    }

    fn select_thread(&self, _thread_id: &str) {}

    fn send_owner_message(
        &self,
        _thread_id: &str,
        _body: &str,
        _now_ms: u64,
        _from_mobile: bool,
    ) -> Result<(RequestKey, MessageKey), SharedString> {
        Err("Boki isn’t ready yet.".into())
    }

    fn decide_approval(
        &self,
        _thread_id: &str,
        _approval_id: &str,
        _choice_id: &str,
        _from_mobile: bool,
    ) -> Result<(), SharedString> {
        Err("Boki isn’t ready yet.".into())
    }

    fn set_remote_listener_enabled(&self, _enabled: bool) {}

    fn set_remote_tunnel_url(&self, _url: SharedString) {}

    fn set_relay_url(&self, _url: SharedString) {}

    fn set_relay_enabled(&self, _enabled: bool) {}

    fn resume_relay(&self) {}

    fn set_lan_direct_enabled(&self, _enabled: bool) {}

    fn set_manual_tailnet_addr(&self, _addr: SharedString) {}

    fn mint_new_pairing_qr(&self) -> Result<(), SharedString> {
        Err("Turn on a way for your phone to get here first.".into())
    }

    fn revoke_phone(&self, _phone_id: &str) {}

    fn set_account_paused(&self, _runtime: &str, _id: &str, _paused: bool) {}

    fn rename_account(&self, _runtime: &str, _id: &str, _label: &str) {}

    fn delete_account(&self, _runtime: &str, _id: &str) {}

    fn start_account_login(&self, _runtime: &str, _account_id: Option<&str>, _label: Option<&str>) {
    }

    fn submit_account_login_code(&self, _code: &str) {}

    fn cancel_account_login(&self) {}

    fn refresh_account_quota(&self, _runtime: &str, _account_id: Option<&str>) {}

    fn save_provider(&self, _draft: ProviderDraft, _api_key: &str) {}

    fn list_provider_presets(&self) {}

    /// The answer carries `ticket`.
    fn list_provider_models(&self, _draft: ProviderDraft, _api_key: &str, _ticket: u64) {}

    fn remove_provider(&self, _name: &str) {}

    fn allow_agent(&self, _id: &str, _may: bool) {}

    fn look_for_agents(&self) {}
    fn brain_maintenance(&self, _request: BrainRequest) {}

    fn pin_skill(&self, _id: &str, _path: &str) {}

    fn remove_skill(&self, _id: &str) {}

    fn install_plugin(&self, _path: &str) {}

    fn remove_plugin(&self, _name: &str) {}

    fn add_remote_mcp(&self, _name: &str, _url: &str, _bearer_token: Option<&str>, _done: Done) {}

    fn set_mcp_token(&self, _id: &str, _token: &str, _done: Done) {}

    /// The answer carries `ticket`.
    fn list_mcp_tools(&self, _id: &str, _ticket: u64) {}

    fn remove_remote_mcp(&self, _name: &str) {}

    fn allow_mcp_tool(&self, _server_url: &str, _tool_name: &str) {}

    fn revoke_mcp_tool(&self, _server_url: &str, _tool_name: &str) {}

    fn pair_mobile(&self, _tunnel_url: &str, _qr_uri: &str) -> Result<(), SharedString> {
        Err("Boki isn’t ready yet.".into())
    }

    fn request_mobile_sync(&self) {}

    fn unpair_mobile(&self) {}

    fn cancel_turn(&self, _thread_id: &str, _turn_id: &str) {}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrainRequest {
    Check,
    Install(String),
    Update(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrainOffer {
    Install,
    Update(String),
}

/// Plain Rust state snapshot driving both the reactive UI store and headless unit tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BokiState {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub board: crate::board::Board,
    /// Inbox entries that changed and that no notification tells of yet.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub inbox_changes: Vec<byok_bot_collaboration::rules::OutboxItem>,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub board_reply: Option<Result<String, String>>,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub board_busy: bool,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub messengers: crate::messenger::States,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub wechat: crate::wechat::State,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub connections:
        std::collections::BTreeMap<crate::connectors::Provider, crate::connectors::State>,
    pub drafts: HashMap<SharedString, SharedString>,
    /// The files that go with the draft of a thread.
    pub attached: HashMap<SharedString, Vec<PathBuf>>,
    pub memory_view: Option<MemoryView>,
    pub remote_speakers: HashMap<SharedString, SharedString>,
    pub desktop_tab: DesktopTab,
    pub mobile_screen: MobileScreen,
    pub active_thread_id: SharedString,
    /// The chat last opened on the right of a bot's main one.
    pub side_thread_id: Option<SharedString>,
    pub threads: Vec<ThreadSummary>,
    pub messages: Transcript,
    pub pending_requests: Vec<PendingRequest>,
    pub pending_approvals: HashMap<SharedString, PendingApproval>,
    pub approval_in_flight: Option<SharedString>,
    pub maintenance_lock: MaintenanceLockState,
    pub host_port_count: u16,
    pub tray_ready: bool,
    pub host_stopped: Option<HostStopped>,
    pub accounts: Vec<AccountRecord>,
    pub supported_account_runtimes: Vec<SharedString>,
    pub account_login: AccountLoginUiState,
    pub providers: Vec<ProviderRecord>,
    pub provider_presets: Lookup<Vec<ProviderPreset>>,
    /// What the service in the open form offers.
    pub provider_models: Lookup<Vec<ProviderModel>>,
    /// An answer for an earlier form or key has an earlier ticket.
    pub provider_models_ticket: u64,
    pub agents: Vec<LocalAgent>,
    pub looking_for_agents: bool,
    pub brain_offers: std::collections::BTreeMap<String, BrainOffer>,
    pub checking_brains: bool,
    pub brain_pending: Option<BrainRequest>,
    pub brain_failed: bool,
    pub skills: Vec<SkillRecord>,
    pub plugins: Vec<PluginRecord>,
    pub mcp_servers: Vec<McpServerRecord>,
    pub mcp_allowlist: Vec<McpAllowlistEntry>,
    /// What the last look at each server found, by its id.
    pub mcp_looks: std::collections::HashMap<SharedString, McpLook>,
    /// The ticket of the last look, so that a late answer never counts for a newer one.
    pub mcp_ticket: u64,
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
}

impl Default for BokiState {
    fn default() -> Self {
        Self {
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            board: Default::default(),
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            inbox_changes: Vec::new(),
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            board_reply: None,
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            board_busy: false,
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            messengers: Default::default(),
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            wechat: Default::default(),
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            connections: Default::default(),
            drafts: HashMap::new(),
            attached: HashMap::new(),
            memory_view: None,
            remote_speakers: HashMap::new(),
            desktop_tab: DesktopTab::Chat,
            mobile_screen: MobileScreen::Pairing,
            active_thread_id: SharedString::default(),
            side_thread_id: None,
            threads: Vec::new(),
            messages: Transcript::default(),
            pending_requests: Vec::new(),
            pending_approvals: HashMap::new(),
            approval_in_flight: None,
            maintenance_lock: MaintenanceLockState::Unlocked,
            host_port_count: 0,
            tray_ready: false,
            host_stopped: None,
            accounts: Vec::new(),
            supported_account_runtimes: Vec::new(),
            account_login: AccountLoginUiState::Idle,
            providers: Vec::new(),
            provider_presets: Lookup::Idle,
            provider_models: Lookup::Idle,
            provider_models_ticket: 0,
            agents: Vec::new(),
            looking_for_agents: false,
            brain_offers: Default::default(),
            checking_brains: false,
            brain_pending: None,
            brain_failed: false,
            skills: Vec::new(),
            plugins: Vec::new(),
            mcp_servers: Vec::new(),
            mcp_allowlist: Vec::new(),
            mcp_looks: Default::default(),
            mcp_ticket: 0,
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
        }
    }
}

impl BokiState {
    /// What the last look at `server` found. Nothing after its address changed.
    pub fn mcp_state(&self, server: &McpServerRecord) -> Option<&McpState> {
        self.mcp_looks
            .get(&server.id)
            .filter(|look| look.url == server.url)
            .map(|look| &look.state)
    }

    /// The bot a thread belongs to. Empty where only names are known, as on a phone.
    pub fn bot_of(&self, thread: &str) -> SharedString {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        if let Some(bot) = self.board.thread_bots.get(thread) {
            return bot.clone().into();
        }
        let _ = thread;
        SharedString::default()
    }

    /// The main chat of the bot a thread belongs to: the thread itself, or the one it works for.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn main_of(&self, thread: &str) -> Option<&str> {
        let bot = self.board.thread_bots.get(thread)?;
        let agent = self.board.agents.iter().find(|a| a.id == *bot)?;
        Some(&agent.main)
    }

    pub fn speaker(&self, id: &str) -> SharedString {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        if let Some(bot) = self.board.thread_bots.get(id)
            && let Some(a) = self.board.agents.iter().find(|a| a.id == *bot)
        {
            return a.name.clone().into();
        }
        self.remote_speakers
            .iter()
            .find(|(tid, _)| tid.as_ref() == id)
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| "Boki".into())
    }

    /// Empty initial state for Desktop while `PersonalHostBridge` opens and hydrates from SQLite
    /// and `DeviceRoot`.
    pub fn new_desktop_initializing() -> Self {
        Self::default()
    }

    /// Empty initial state for an unpaired Mobile client before any Host pairing completes.
    pub fn new_mobile_unpaired() -> Self {
        Self::default()
    }

    // The Host retains request keys beyond the lifetime of this store.
    pub(crate) fn alloc_id(prefix: &str) -> Result<SharedString, &'static str> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| "Boki couldn’t do that. Try again.")?;
        Ok(format!("{prefix}-{:032x}", u128::from_be_bytes(nonce)).into())
    }

    /// Selects a thread without auto-marking `ready-for-review` read/accepted/closed.
    pub fn select_thread(&mut self, thread_id: &str) {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        if crate::managed::owns(thread_id) {
            return;
        }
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
            return Err("Write something first.");
        }
        if self.maintenance_lock.blocks_mutations() {
            return Err("Boki is updating. Try again in a moment.");
        }
        if from_mobile && !self.mobile_connection.actions_enabled() {
            return Err("Still catching up with your computer.");
        }

        let request_key = RequestKey(Self::alloc_id("req")?);
        let message_key = MessageKey(Self::alloc_id("msg")?);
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
                if let Some(msg) = self
                    .messages
                    .rows
                    .iter_mut()
                    .find(|m| m.key == req.message_key)
                {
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
                if let Some(msg) = self.messages.rows.iter_mut().find(|m| m.key == message_key) {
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
                if let Some(msg) = self.messages.rows.iter_mut().find(|m| m.key == message_key) {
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
            return Err("Boki is updating. Try again in a moment.");
        }
        if from_mobile && !self.mobile_connection.actions_enabled() {
            return Err("Still catching up with your computer.");
        }
        let Some(approval) = self.pending_approvals.get(thread_id) else {
            return Err("This question was already answered.");
        };
        if approval.approval_id.as_ref() != approval_id {
            return Err("This question was already answered.");
        }
        let Some(choice) = approval.choices.iter().find(|c| c.id.as_ref() == choice_id) else {
            return Err("This question was already answered.");
        };
        if from_mobile && choice.desktop_only {
            return Err("That can only be done on your computer.");
        }

        let key = MessageKey(Self::alloc_id("msg")?);
        let target = approval.target.clone();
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
                "Working".into()
            } else {
                "Ready".into()
            };
        }
        self.messages.push(MessageItem {
            key,
            thread_id: SharedString::from(thread_id.to_owned()),
            request_key: None,
            turn_id: Some(turn_id),
            author: MessageAuthor::System,
            text: SharedString::from(if approved {
                format!("Allowed: {target}")
            } else {
                format!("Not allowed: {target}")
            }),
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
        if !enabled {
            self.pairing.bind_addr = "127.0.0.1:0".into();
            if !self.relay_enabled {
                self.pairing.pairing_uri = None;
                self.pairing.qr_expires_in_secs = 0;
            }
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
        if let Some(msg) = self.messages.rows.iter_mut().find(|m| m.key == *key) {
            msg.entry_animated = true;
        }
    }
}

/// Progress ticks have a different cadence from workspace snapshots. Keep history and
/// navigation out of the dependency graph of a streaming step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub live_steps: Vec<LiveStep>,
    pub todos_by_turn: HashMap<TurnId, Vec<TodoItem>>,
}

/// Reactive `Copy` store handle backed by private signals.
#[derive(Clone, Copy)]
pub struct BokiStore {
    state: Signal<BokiState>,
    pub progress: Signal<Progress>,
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
            progress: signal(Progress::default()),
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

    pub(crate) fn request_quit(&self) -> bool {
        if self.read_untracked(|s| s.maintenance_lock.blocks_mutations()) {
            nsh_design::toast_error(crate::ui::tr("tray.updating"));
            return false;
        }
        let stopped = self
            .backend
            .with(|backend| backend.as_ref().and_then(|b| b.shutdown()));
        // The platform's final quit callback gives the worker too little time to drain.
        spawn(async move {
            if let Some(stopped) = stopped {
                let _ = stopped.await;
            }
            nsh_core::element::desktop::quit();
        });
        true
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn board_action(&self, action: crate::board::BoardAction) {
        if self.read(|s| s.maintenance_lock.blocks_mutations()) {
            self.set_notice(Some("Boki is updating. Try again in a moment.".into()));
            return;
        }
        if self.read_untracked(|s| s.board_busy) {
            return;
        }
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            self.update(|s| {
                s.board_reply = None;
                s.board_busy = true;
            });
            backend.board_action(action)
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn search_code_tasks(&self, answer: Answer<Vec<crate::tasks::TaskSearchItem>>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.search_code_tasks(answer);
        }
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn project_remotes(&self, folder: String, answer: Answer<Vec<String>>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.project_remotes(folder, answer);
        }
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn preview_project(
        &self,
        folder: String,
        remote: Option<String>,
        target: Option<String>,
        answer: Answer<crate::tasks::Project>,
    ) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.preview_project(folder, remote, target, answer);
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn active_code_tasks(&self, answer: Answer<Vec<crate::managed::Active>>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.active_code_tasks(answer);
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn waiting_code_tasks(&self, answer: Answer<Vec<crate::managed::Waiting>>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.waiting_code_tasks(answer);
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn may_begin(&self, answer: Answer<Option<crate::tasks::Switch>>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.may_begin(answer);
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn review_recovery(
        &self,
        action: crate::managed::ReviewRecovery,
        answer: Answer<Option<crate::managed::ReviewHandle>>,
    ) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.review_recovery(action, answer);
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn manage(
        &self,
        task: String,
        revision: u64,
        action: crate::managed::Action,
        answer: Answer<Option<crate::managed::Report>>,
    ) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.manage(task, revision, action, answer);
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn work(
        &self,
        task: String,
        action: crate::managed::WorkAction,
        answer: Answer<crate::managed::Work>,
    ) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.work(task, action, answer);
        }
    }
    #[cfg(target_os = "macos")]
    pub fn screenshot(
        &self,
        task: String,
        evidence: Option<String>,
        original: bool,
        answer: Answer<Option<crate::managed::Picture>>,
    ) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.screenshot(task, evidence, original, answer);
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn check_output(&self, task: String, evidence: String, answer: Answer<String>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.check_output(task, evidence, answer);
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn project_rules(&self, project: String, answer: Answer<crate::tasks::StoredRules>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.project_rules(project, answer);
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn task_command(&self, command: TaskCommand, answer: Answer<TaskDone>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.task_command(command, answer);
        }
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn tasks(&self, query: TaskQuery, answer: Answer<TaskView>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.tasks(query, answer);
        }
    }

    /// Not a [`Self::board_action`]: it answers nobody, and holds no button back meanwhile.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn read_chats(&self, threads: Vec<String>) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.read_chats(threads);
        }
    }

    pub fn read_memory(&self, bot: String, query: String) {
        if let Some(b) = self.backend.with(|b| b.clone()) {
            self.update(|s| {
                s.memory_view = Some(MemoryView {
                    bot: bot.clone(),
                    query: query.clone(),
                    result: None,
                })
            });
            b.read_memory(bot, query)
        }
    }

    pub fn keep_files(&self, thread: String, files: Vec<PathBuf>, kept: KeptFiles) {
        if let Some(b) = self.backend.with(|b| b.clone()) {
            b.keep_files(thread, files, kept);
        }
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
        if self.read_untracked(|s| matches!(s.maintenance_lock, MaintenanceLockState::Installing)) {
            return;
        }
        if let Some(b) = self.backend.with(|b| b.clone()) {
            b.maintenance(next.clone())
        }
        self.state.update(|s| s.maintenance_lock = next);
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn messenger(&self, app: byok_channels::chat::App, cmd: crate::messenger::Command) {
        if !self.read_untracked(|s| s.maintenance_lock.blocks_mutations())
            && let Some(b) = self.backend.with(|b| b.clone())
        {
            b.messenger(app, cmd);
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn wechat(&self, cmd: crate::wechat::Command) {
        if self.read_untracked(|s| s.maintenance_lock.blocks_mutations()) {
            return;
        }
        if let Some(b) = self.backend.with(|b| b.clone()) {
            b.wechat(cmd)
        }
    }
    pub fn set_suggestions(&self, enabled: bool) {
        if let Some(backend) = self.backend.get() {
            backend.set_suggestions(enabled)
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn connection(&self, p: crate::connectors::Provider, op: crate::connectors::Action) {
        if self.read_untracked(|s| s.maintenance_lock.blocks_mutations()) {
            return;
        }
        if let Some(b) = self.backend.get() {
            b.connection(p, op)
        }
    }
    pub fn check_update(&self) {
        if let Some(b) = self.backend.with(|b| b.clone()) {
            // One update at a time.
            if !self.read_untracked(|s| {
                matches!(
                    s.maintenance_lock,
                    MaintenanceLockState::Unlocked | MaintenanceLockState::Failed { .. }
                )
            }) {
                return;
            }
            self.update(|s| {
                s.maintenance_lock = MaintenanceLockState::Checking;
                s.last_notice = None;
            });
            b.check_update();
        }
    }

    pub fn start_again(&self) {
        let idle = self.read_untracked(|s| s.host_stopped.as_ref().is_some_and(|h| !h.trying));
        if let Some(backend) = self.backend.get().filter(|_| idle) {
            self.update(|s| {
                if let Some(stopped) = &mut s.host_stopped {
                    stopped.trying = true;
                }
            });
            backend.start_again();
        }
    }

    pub fn set_account_paused(&self, runtime: &str, id: &str, paused: bool) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.set_account_paused(runtime, id, paused);
        }
    }

    pub fn rename_account(&self, runtime: &str, id: &str, label: &str) {
        let trimmed = label.trim().to_owned();
        if trimmed.is_empty()
            || self
                .state
                .with_untracked(|s| s.maintenance_lock.blocks_mutations())
        {
            return;
        }
        let next_name = SharedString::from(trimmed.clone());
        self.state.update(|s| {
            if let Some(acct) = s
                .accounts
                .iter_mut()
                .find(|a| !a.is_default && a.runtime == runtime && a.id == id)
            {
                acct.display_name = next_name.clone();
            }
        });
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.rename_account(runtime, id, &trimmed);
        }
    }

    pub fn delete_account(&self, runtime: &str, id: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.delete_account(runtime, id);
        }
    }

    pub fn start_account_login(
        &self,
        runtime: &str,
        account_id: Option<&str>,
        label: Option<&str>,
    ) {
        let runtime_trimmed = runtime.trim().to_owned();
        if runtime_trimmed.is_empty()
            || self.state.with_untracked(|s| {
                s.maintenance_lock.blocks_mutations()
                    || matches!(s.account_login, AccountLoginUiState::Running { .. })
            })
        {
            return;
        }
        let account_owned = account_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let label_owned = label
            .map(str::trim)
            .filter(|lbl| !lbl.is_empty())
            .map(str::to_owned);
        let running = AccountLoginUiState::Running {
            runtime: SharedString::from(runtime_trimmed.clone()),
            account_id: account_owned.clone().map(SharedString::from),
            url: None,
            user_code: None,
            needs_code: false,
            code_submitted: false,
        };
        self.state.update(|s| s.account_login = running);
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.start_account_login(
                &runtime_trimmed,
                account_owned.as_deref(),
                label_owned.as_deref(),
            );
        }
    }

    pub fn submit_account_login_code(&self, code: &str) {
        let trimmed = code.trim();
        if trimmed.is_empty()
            || self
                .state
                .with_untracked(|s| s.maintenance_lock.blocks_mutations())
        {
            return;
        }
        self.state.update(|s| {
            if let AccountLoginUiState::Running { code_submitted, .. } = &mut s.account_login {
                *code_submitted = true;
            }
        });
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.submit_account_login_code(trimmed);
        }
    }

    pub fn cancel_account_login(&self) {
        let not_running = self
            .state
            .with_untracked(|s| !matches!(s.account_login, AccountLoginUiState::Running { .. }));
        if not_running || self.backend.with(|b| b.is_none()) {
            self.state
                .update(|s| s.account_login = AccountLoginUiState::Idle);
        }
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.cancel_account_login();
        }
    }

    pub fn refresh_account_quota(&self, runtime: &str, account_id: Option<&str>) {
        let runtime_trimmed = runtime.trim().to_owned();
        if runtime_trimmed.is_empty() {
            return;
        }
        let managed = account_id
            .map(str::trim)
            .filter(|id| !id.is_empty() && *id != "default");
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.refresh_account_quota(&runtime_trimmed, managed);
        }
    }

    pub fn cancel_turn(&self, thread_id: &str, turn_id: &str) {
        let blocked = self
            .state
            .with_untracked(|s| s.maintenance_lock.blocks_mutations());
        if blocked {
            return;
        }
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.cancel_turn(thread_id, turn_id);
        }
    }

    pub fn save_provider(&self, draft: ProviderDraft, api_key: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.save_provider(draft, api_key);
        }
    }

    /// Asks for the services that the runtime knows, unless they are here or on their way.
    pub fn list_provider_presets(&self) {
        let known = self
            .state
            .with_untracked(|s| matches!(s.provider_presets, Lookup::Running | Lookup::Ready(_)));
        if !known && let Some(backend) = self.backend.with(|b| b.clone()) {
            self.update(|s| s.provider_presets = Lookup::Running);
            backend.list_provider_presets();
        }
    }

    /// Asks the service of `draft` what models it has.
    pub fn list_provider_models(&self, draft: ProviderDraft, api_key: &str) {
        self.forget_provider_models();
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            self.update(|s| s.provider_models = Lookup::Running);
            let ticket = self.state.with_untracked(|s| s.provider_models_ticket);
            backend.list_provider_models(draft, api_key, ticket);
        }
    }

    /// Another service or key: what was asked for no longer counts.
    pub fn forget_provider_models(&self) {
        self.update(|s| {
            s.provider_models_ticket += 1;
            s.provider_models = Lookup::Idle;
        });
    }

    pub fn remove_provider(&self, name: &str) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.remove_provider(name);
        }
    }

    pub fn look_for_agents(&self) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.look_for_agents();
        }
    }

    pub fn brain_maintenance(&self, request: BrainRequest) {
        if self.read_untracked(|s| {
            s.brain_pending.is_some() || (s.checking_brains && request == BrainRequest::Check)
        }) {
            return;
        }
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            self.update(|s| {
                if request == BrainRequest::Check {
                    s.checking_brains = true;
                    s.brain_offers.clear();
                } else {
                    s.brain_pending = Some(request.clone());
                }
                s.brain_failed = false;
            });
            backend.brain_maintenance(request);
        }
    }

    pub fn allow_agent(&self, id: &str, may: bool) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.allow_agent(id, may);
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

    pub fn add_remote_mcp(&self, name: &str, url: &str, bearer_token: Option<&str>, done: Done) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.add_remote_mcp(name, url, bearer_token, done);
        }
    }

    /// Another token for a server that stays where it is.
    pub fn set_mcp_token(&self, id: &str, token: &str, done: Done) {
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            backend.set_mcp_token(id, token, done);
        }
    }

    /// Asks a server which tools it has.
    pub fn look_at_mcp(&self, id: &str) {
        let Some(url) = self.read_untracked(|s| {
            (!s.maintenance_lock.blocks_mutations())
                .then(|| s.mcp_servers.iter().find(|m| m.id == id))
                .flatten()
                .map(|m| m.url.clone())
        }) else {
            return;
        };
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            let ticket = self.read_untracked(|s| s.mcp_ticket) + 1;
            self.update(|s| {
                s.mcp_ticket = ticket;
                let look = McpLook {
                    url,
                    ticket,
                    state: McpState::Checking,
                };
                s.mcp_looks.insert(id.to_owned().into(), look);
            });
            backend.list_mcp_tools(id, ticket);
        }
    }

    /// Looks again at each server that failed: it may be well by now.
    pub fn retry_mcp(&self) {
        let failed = self.read_untracked(|s| {
            s.mcp_servers
                .iter()
                .filter(|m| matches!(s.mcp_state(m), Some(McpState::Failed(_))))
                .map(|m| m.id.clone())
                .collect::<Vec<_>>()
        });
        for id in failed {
            self.look_at_mcp(&id);
        }
    }

    /// The servers that nobody looked at yet.
    pub fn unseen_mcp(&self) -> Vec<SharedString> {
        self.read(|s| {
            if s.maintenance_lock.blocks_mutations() {
                return Vec::new();
            }
            s.mcp_servers
                .iter()
                .filter(|m| s.mcp_state(m).is_none())
                .map(|m| m.id.clone())
                .collect()
        })
    }

    /// Looks once at each service that nobody looked at since Boki started. Signs in nowhere.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn check_connections(
        &self,
        services: impl IntoIterator<Item = crate::connectors::Provider>,
    ) {
        for p in services {
            if self.read_untracked(|s| s.connections.get(&p).is_none_or(|c| c.unchecked())) {
                self.connection(p, crate::connectors::Action::Check);
            }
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
        Err("Turn on a way for your phone to get here first.".into())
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

    /// Fills in the pairing form from a link that opened the app. A phone that is already paired
    /// keeps its computer.
    pub fn receive_pairing_link(&self, link: String) {
        self.state.update(|s| {
            if !s.has_saved_mobile_pairing {
                s.mobile_pairing_code = link.into();
                s.last_notice = None;
            }
        });
    }

    pub fn pair_mobile(&self) -> Result<(), SharedString> {
        let (tunnel_url, qr_uri) = self
            .state
            .with_untracked(|s| (s.mobile_tunnel_url.clone(), s.mobile_pairing_code.clone()));
        if let Some(backend) = self.backend.with(|b| b.clone()) {
            return backend.pair_mobile(&tunnel_url, &qr_uri);
        }
        Err("Boki isn’t ready yet.".into())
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
