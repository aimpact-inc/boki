//! Domain projections held in [`crate::store::BokiStore`].

use nsh_core::prelude::SharedString;

use super::identities::{MessageKey, RequestKey, TurnId};

/// Distinguishes the primary personal thread from delegated task threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThreadKind {
    Main,
    Task,
}

/// Host-projected thread status (never inferred from animation timers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThreadStatus {
    Idle,
    Waiting,
    Working,
    NeedsYou,
    ReadyForReview,
    Resolved,
    Failed,
    Blocked,
    Offline,
}

impl ThreadStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => crate::ui::locale::l("Ready"),
            Self::Waiting => crate::ui::locale::l("Waiting"),
            Self::Working => crate::ui::locale::l("Working"),
            Self::NeedsYou => crate::ui::locale::l("Needs you"),
            Self::ReadyForReview => crate::ui::locale::l("Ready for review"),
            Self::Resolved => crate::ui::locale::l("Resolved"),
            Self::Failed => crate::ui::locale::l("Failed"),
            Self::Blocked => crate::ui::locale::l("Blocked"),
            Self::Offline => crate::ui::locale::l("Offline"),
        }
    }
}

/// Explicit reason triggering `needs-you` (other failures stay in status alerts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NeedsYouReason {
    Question,
    Card,
    ToolApproval,
}

impl NeedsYouReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Question => crate::ui::locale::l("Question"),
            Self::Card => crate::ui::locale::l("Card decision"),
            Self::ToolApproval => crate::ui::locale::l("Tool approval"),
        }
    }
}

/// Three-tier approval boundary aligned with Host ADR-0019.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalTier {
    /// Supported across all runtimes (`Ask` / `Card`).
    BotCardOrQuestion,
    /// Single-shot execution gate (`pi` built-in + `Gateway` MCP only; `codex`/`claude` native
    /// built-in tools have `tool_gate: false`).
    ToolGate,
    /// Desktop-only persistent policy grant (`AlwaysAllow`).
    RemoteApprover,
}

/// Explicit action choice shown on a `Question`, `Card`, or `ToolGate` bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalChoice {
    pub id: SharedString,
    pub label: SharedString,
    pub approve: bool,
    pub desktop_only: bool,
}

/// `0..=1` head pending approval bound to a [`TurnId`] and `attempt_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    pub approval_id: SharedString,
    pub attempt_id: SharedString,
    pub turn_id: TurnId,
    pub tier: ApprovalTier,
    pub reason: NeedsYouReason,
    pub actor: SharedString,
    pub target: SharedString,
    pub impact: SharedString,
    pub tool_name: Option<SharedString>,
    pub choices: Vec<ApprovalChoice>,
    pub allow_always_on_desktop: bool,
}

/// Author of a chat message bubble.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageAuthor {
    Owner,
    Assistant,
    System,
}

/// Chat bubble stored in `virtual_list`, strictly keyed by [`MessageKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageItem {
    pub key: MessageKey,
    pub thread_id: SharedString,
    pub request_key: Option<RequestKey>,
    pub turn_id: Option<TurnId>,
    pub author: MessageAuthor,
    pub text: SharedString,
    pub delivery_note: Option<SharedString>,
    pub entry_animated: bool,
    pub coalesced: bool,
}

/// Single `Live` progress step attached to a [`TurnId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStep {
    pub seq: u64,
    pub turn_id: TurnId,
    pub summary: SharedString,
    pub detail: Option<SharedString>,
}

/// Latest `todo_progress` item attached to a [`TurnId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub id: SharedString,
    pub label: SharedString,
    pub done: bool,
}

/// Thread summary projected into the sidebar / thread list (`virtual_list`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSummary {
    pub id: SharedString,
    pub title: SharedString,
    pub subtitle: SharedString,
    pub kind: ThreadKind,
    pub status: ThreadStatus,
    pub needs_you_reason: Option<NeedsYouReason>,
    pub review_seq: u64,
    pub unread: bool,
    pub active_turn_id: Option<TurnId>,
    pub runtime_label: SharedString,
    pub tool_gate_supported: bool,
}

/// Three-state native full-package update handover guard (`ADR-0052`; zero `.nshpkg` OTA).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaintenanceLockState {
    Checking,
    Installing,
    Unlocked,
    Draining { reason: SharedString },
    ReadyForHandover { version: SharedString },
    Failed { message: SharedString },
}

impl MaintenanceLockState {
    pub const fn blocks_mutations(&self) -> bool {
        matches!(
            self,
            Self::Draining { .. }
                | Self::ReadyForHandover { .. }
                | Self::Installing
                | Self::Checking
        )
    }

    pub fn label(&self) -> SharedString {
        match self {
            Self::Unlocked => SharedString::from(crate::ui::locale::l("Unlocked")),
            Self::Checking => SharedString::from(crate::ui::locale::l("Checking signed releases…")),
            Self::Installing => {
                SharedString::from(crate::ui::locale::l("Installing verified update…"))
            }
            Self::Draining { reason } => SharedString::from(crate::ui::locale::local_format!(
                "Draining: {reason}",
                "正在等待任务完成 · {reason}",
                "正在等待任務完成 · {reason}"
            )),
            Self::ReadyForHandover { version } => {
                SharedString::from(crate::ui::locale::local_format!(
                    "Ready to install {version}",
                    "已准备安装 {version}",
                    "已準備安裝 {version}"
                ))
            }
            Self::Failed { message } => SharedString::from(crate::ui::locale::local_format!(
                "Handover failed: {message}",
                "交接失败 · {message}",
                "交接失敗 · {message}"
            )),
        }
    }
}

/// Key custody status projected to Desktop UI without exposing secret key bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKeyState {
    Stored,
    Missing,
    NotNeeded,
}

impl ProviderKeyState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stored => crate::ui::locale::l("Key stored"),
            Self::Missing => crate::ui::locale::l("Key missing"),
            Self::NotNeeded => crate::ui::locale::l("No key needed"),
        }
    }
}

/// Interactive desktop sign-in lifecycle state (desktop-only; never projected to mobile).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AccountLoginUiState {
    #[default]
    Idle,
    Running {
        runtime: SharedString,
        account_id: Option<SharedString>,
        url: Option<SharedString>,
        user_code: Option<SharedString>,
        needs_code: bool,
        code_submitted: bool,
    },
    Completed {
        runtime: SharedString,
        account_id: SharedString,
        summary: SharedString,
    },
    Failed {
        runtime: SharedString,
        message: SharedString,
    },
}

/// Desktop multi-account entry (M4-13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRecord {
    pub id: SharedString,
    pub runtime: SharedString,
    pub display_name: SharedString,
    pub active: bool,
    pub paused: bool,
    pub verification_required: bool,
    pub is_default: bool,
    pub host_state: SharedString,
    pub supports_login: bool,
    pub supports_quota_probe: bool,
    pub quota_summary: Option<SharedString>,
}

/// Desktop model provider entry (never holds raw API keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRecord {
    pub id: SharedString,
    pub name: SharedString,
    pub protocol: SharedString,
    pub base_url: SharedString,
    pub model: SharedString,
    pub key_state: ProviderKeyState,
    pub enabled: bool,
    pub model_hint: SharedString,
}

/// Desktop skill entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRecord {
    pub id: SharedString,
    pub name: SharedString,
    pub description: SharedString,
    pub files: usize,
    pub digest: SharedString,
    pub enabled: bool,
    pub scope: SharedString,
}

/// Desktop plugin entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginRecord {
    pub id: SharedString,
    pub name: SharedString,
    pub enabled: bool,
    pub version: SharedString,
    pub skill_count: usize,
    pub mcp_count: usize,
    pub diagnostics: Vec<SharedString>,
}

/// URL-bound remote MCP tool allowlist entry (ADR-0013; desktop-only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpAllowlistEntry {
    pub server_url: SharedString,
    pub tool_name: SharedString,
}

/// Desktop MCP server entry carrying desktop-only `RemoteApprover` `AlwaysAllow` policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerRecord {
    pub id: SharedString,
    pub name: SharedString,
    pub url: SharedString,
    pub auth_summary: SharedString,
    pub has_secret: bool,
    pub enabled: bool,
    pub always_allow_desktop_only: bool,
    pub transport_note: SharedString,
}

/// Active paired phone device visible on the desktop remote control panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedPhone {
    pub phone_id: SharedString,
    pub device_name: SharedString,
    pub paired_at: SharedString,
    pub last_seen: SharedString,
    pub revoked: bool,
}

/// Opt-in default-off desktop loopback pairing configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingInfo {
    pub listener_enabled: bool,
    pub bind_addr: SharedString,
    pub tunnel_url: SharedString,
    pub pairing_uri: Option<SharedString>,
    pub qr_expires_in_secs: u64,
    pub rate_limited_count: u64,
}

/// Observable lifecycle state of the desktop outbound P5 Host Relay connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayUiState {
    Disabled,
    Connecting,
    Connected { room_url: SharedString },
    Superseded,
    Offline { reason: SharedString },
}

impl RelayUiState {
    pub fn label(&self) -> SharedString {
        match self {
            Self::Disabled => SharedString::from(crate::ui::locale::l("Disabled")),
            Self::Connecting => SharedString::from(crate::ui::locale::l("Connecting")),
            Self::Connected { .. } => SharedString::from(crate::ui::locale::l("Connected")),
            Self::Superseded => SharedString::from(crate::ui::locale::l("Superseded")),
            Self::Offline { reason } => SharedString::from(crate::ui::locale::local_format!(
                "Offline: {reason}",
                "离线 · {reason}",
                "離線 · {reason}"
            )),
        }
    }
}

/// Mobile client connection and foreground reconciliation state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MobileConnectionState {
    Unpaired,
    Connecting,
    /// App resumed or reconnected; all mutating buttons stay disabled until authoritative Host
    /// state refreshes.
    Reconciling,
    Ready,
    Offline {
        reason: SharedString,
    },
    Revoked,
}

impl MobileConnectionState {
    pub const fn actions_enabled(&self) -> bool {
        matches!(self, Self::Ready)
    }

    pub fn label(&self) -> SharedString {
        match self {
            Self::Unpaired => SharedString::from(crate::ui::locale::l("Not paired")),
            Self::Connecting => SharedString::from(crate::ui::locale::l("Connecting")),
            Self::Reconciling => SharedString::from(crate::ui::locale::l("Syncing Host state")),
            Self::Ready => SharedString::from(crate::ui::locale::l("Connected")),
            Self::Offline { reason } => SharedString::from(crate::ui::locale::local_format!(
                "Offline: {reason}",
                "离线 · {reason}",
                "離線 · {reason}"
            )),
            Self::Revoked => SharedString::from(crate::ui::locale::l("Device revoked")),
        }
    }
}

/// Primary desktop workbench navigation sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesktopTab {
    Abilities,
    Connections,
    General,
    Channels,
    Automation,
    Device,
    Team,
    Chat,
    Accounts,
    Providers,
    Skills,
    Plugins,
    Mcp,
    Remote,
    Updates,
}

impl DesktopTab {
    pub const ALL: [Self; 15] = [
        Self::Chat,
        Self::Team,
        Self::General,
        Self::Abilities,
        Self::Connections,
        Self::Channels,
        Self::Device,
        Self::Automation,
        Self::Accounts,
        Self::Providers,
        Self::Skills,
        Self::Plugins,
        Self::Mcp,
        Self::Remote,
        Self::Updates,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Abilities => "abilities",
            Self::Connections => "connections",
            Self::General => "general",
            Self::Channels => "channels",
            Self::Chat => "chat",
            Self::Automation => "automation",
            Self::Device => "device",
            Self::Team => "team",
            Self::Accounts => "accounts",
            Self::Providers => "providers",
            Self::Skills => "skills",
            Self::Plugins => "plugins",
            Self::Mcp => "mcp",
            Self::Remote => "remote",
            Self::Updates => "updates",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Abilities => crate::ui::locale::l("Abilities"),
            Self::Connections => crate::ui::locale::l("Connections"),
            Self::General => crate::ui::locale::l("General"),
            Self::Channels => crate::ui::locale::l("Channels"),
            Self::Chat => crate::ui::locale::l("Chat"),
            Self::Automation => crate::ui::locale::l("Routines"),
            Self::Device => crate::ui::locale::l("Device"),
            Self::Team => crate::ui::locale::l("All bots"),
            Self::Accounts => crate::ui::locale::l("Accounts"),
            Self::Providers => crate::ui::locale::l("Providers"),
            Self::Skills => crate::ui::locale::l("Skills"),
            Self::Plugins => crate::ui::locale::l("Plugins"),
            Self::Mcp => "MCP",
            Self::Remote => crate::ui::locale::l("Mobile Remote"),
            Self::Updates => crate::ui::locale::l("Updates"),
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Abilities => "sliders-horizontal",
            Self::Connections => "link-2",
            Self::General => "settings",
            Self::Channels => "send",
            Self::Chat => "message-square",
            Self::Automation => "calendar-clock",
            Self::Device => "cpu",
            Self::Team => "users-round",
            Self::Accounts => "users-round",
            Self::Providers => "cpu",
            Self::Skills => "sparkles",
            Self::Plugins => "blocks",
            Self::Mcp => "plug",
            Self::Remote => "link-2",
            Self::Updates => "download",
        }
    }
}

/// Mobile shell routes (strictly limited — zero admin/key/account/AlwaysAllow views).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobileScreen {
    Pairing,
    Threads,
    Chat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryView {
    pub bot: String,
    pub query: String,
    pub result: Option<Result<Vec<(String, String)>, String>>,
}
