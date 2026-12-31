//! Domain projections held in [`crate::store::BokiStore`].

use nsh_core::prelude::SharedString;

use super::identities::{MessageKey, RequestKey, TurnId};
use crate::quota::QuotaState;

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

/// Explicit reason triggering `needs-you` (other failures stay in status alerts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NeedsYouReason {
    Question,
    Card,
    ToolApproval,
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
    Downloading { version: SharedString },
    Installing,
    Unlocked,
    Draining { reason: SharedString },
    ReadyForHandover { version: SharedString },
    Failed { message: SharedString },
}

impl MaintenanceLockState {
    pub const fn blocks_mutations(&self) -> bool {
        matches!(self, Self::Draining { .. } | Self::Installing)
    }
}

/// Why this computer's part of Boki does not run, and what helps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostStopped {
    pub why: SharedString,
    pub help: StartHelp,
    /// The person chose the way on, and Boki is starting again.
    pub trying: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartHelp {
    /// The system has to ask the person whether Boki may use its key.
    AllowKeys,
    TryAgain,
    /// Starting again cannot help.
    Quit,
}

/// Key custody status projected to Desktop UI without exposing secret key bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKeyState {
    Stored,
    Missing,
    NotNeeded,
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
    /// Somebody signed in meanwhile, and Boki uses that only after the next look for agents.
    pub look_again: bool,
    pub is_default: bool,
    pub host_state: SharedString,
    pub supports_login: bool,
    pub supports_quota_probe: bool,
    pub quota: QuotaState,
}

/// Desktop model provider entry (never holds raw API keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRecord {
    pub profile_hash: SharedString,
    pub id: SharedString,
    pub name: SharedString,
    pub protocol: SharedString,
    pub base_url: SharedString,
    pub model: SharedString,
    pub key_state: ProviderKeyState,
    pub enabled: bool,
    /// The most tokens of one answer, when the owner chose a limit other than the default.
    pub answer_limit: Option<u64>,
}

/// How a service of the catalog is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderAccess {
    /// Its maker's own address, with a key.
    Api,
    /// Another app on this computer that passes requests on.
    Gateway,
    /// A model server on this computer.
    Local,
}

/// One way to speak to a service, and the address for it. The address is empty when each customer
/// has their own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRoute {
    pub protocol: &'static str,
    pub base_url: SharedString,
}

/// A service that the runtime knows. `vendor` and `plan` are the runtime's names for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderPreset {
    pub vendor: SharedString,
    pub plan: Option<SharedString>,
    pub name: SharedString,
    pub access: ProviderAccess,
    /// The preferred one first.
    pub routes: Vec<ProviderRoute>,
}

impl ProviderPreset {
    /// The route for a model that speaks `protocols`, best first.
    pub fn route(&self, protocols: &[&str]) -> Option<&ProviderRoute> {
        protocols
            .iter()
            .find_map(|protocol| self.routes.iter().find(|r| r.protocol == *protocol))
            .or(self.routes.first())
    }
}

/// A model that a service offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderModel {
    pub id: SharedString,
    /// What it speaks, best first. Empty when the service does not say.
    pub protocols: Vec<&'static str>,
}

/// Something the window asked the Host for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Lookup<T> {
    #[default]
    Idle,
    Running,
    Ready(T),
    Failed,
}

/// A model profile as the owner fills it in. The key goes beside it, never in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderDraft {
    pub name: String,
    /// The [`ProviderPreset`] it came from. Without one the runtime takes it for an unknown service.
    pub vendor: Option<String>,
    pub plan: Option<String>,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub answer_limit: String,
    /// The service also answers without a key.
    pub key_optional: bool,
}

/// What keeps an agent of this computer from working, if anything does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Ready,
    SignedOut,
    TooOld,
    Broken,
    DetectedOnly,
    Unknown,
    NonSubscription,
}

/// A model that an agent of this computer offers, as the agent names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentModel {
    pub id: String,
    pub name: SharedString,
    /// How long it can think, in the order and the words of the agent. Empty when it has no choice.
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
    /// The agent uses this one when nobody names a model.
    pub is_default: bool,
}

/// What a Bot names when it uses an agent of this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentChoice<'a> {
    pub agent: &'a str,
    /// Without one the agent uses the model that its user has set.
    pub model: Option<&'a str>,
}

/// An agent on this computer that brings its own model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAgent {
    pub id: String,
    pub version: Option<String>,
    pub state: AgentState,
    /// It has said that somebody is signed in, with a subscription.
    pub subscribed: bool,
    /// Nobody can keep it from what it would have to ask about.
    pub never_asks: bool,
    /// It can be held to reading (used for untrusted outside input and nightly dreams).
    pub can_only_read: bool,
    pub effort: bool,
    /// Whether the owner lets this agent run without asking (both main chat and tasks).
    pub allowed: bool,
    pub can_resume: bool,
    /// Empty until the agent has listed them, and for one that lists none.
    pub models: Vec<AgentModel>,
}

impl LocalAgent {
    /// Tells an agent from the profile of a model, whose name never has a colon.
    const PREFIX: &str = "agent:";
    pub(crate) const RETIRED_CURSOR: &str = "cursor";
    pub(crate) const GROK_BUILD: &str = "grok";

    /// How a Bot names this agent where it otherwise names a model.
    pub fn choice(&self) -> String {
        format!("{}{}", Self::PREFIX, self.id)
    }

    /// How a Bot names this agent together with one of its models.
    pub fn choice_of(&self, model: &str) -> String {
        format!("{}:{model}", self.choice())
    }

    /// What a [`choice`](Self::choice) or [`choice_of`](Self::choice_of) names. The name of a model
    /// may have colons of its own.
    pub fn chosen(choice: &str) -> Option<AgentChoice<'_>> {
        let named = choice.strip_prefix(Self::PREFIX)?;
        let (agent, model) = named
            .split_once(':')
            .map_or((named, None), |(agent, model)| (agent, Some(model)));
        Some(AgentChoice { agent, model })
    }

    /// Whether it can be asked for `model`. Before it has listed its models only it can tell.
    pub fn offers(&self, model: &str) -> bool {
        self.models.is_empty() || self.models.iter().any(|m| m.id == model)
    }

    /// The one that answers for `model`, or for no name at all, as far as the agent has said.
    pub fn model(&self, model: Option<&str>) -> Option<&AgentModel> {
        self.models
            .iter()
            .find(|m| model.map_or(m.is_default, |model| m.id == model))
    }

    /// Whether `model` can think for `effort`. Before it has listed its models only it can tell.
    pub fn takes_effort(&self, model: Option<&str>, effort: &str) -> bool {
        self.effort
            && (self.models.is_empty()
                || self
                    .model(model)
                    .is_some_and(|m| m.efforts.iter().any(|level| level == effort)))
    }

    /// Why it cannot take a turn. These are whole sentences that `said.*` has in every language.
    pub fn refusal(&self) -> Option<&'static str> {
        match self.state {
            AgentState::DetectedOnly => Some("This installed agent has no Boki driver."),
            AgentState::Unknown => Some("Boki could not verify this agent’s login."),
            AgentState::NonSubscription => Some("This agent is not using a subscription."),
            AgentState::SignedOut if self.id == Self::GROK_BUILD => {
                Some("Run grok login in Terminal, then scan again in Settings › Models.")
            }
            AgentState::SignedOut => Some("Sign in to this bot’s agent first."),
            AgentState::TooOld => Some("Update this bot’s agent first."),
            AgentState::Broken => Some("This bot’s agent doesn’t start on this computer."),
            AgentState::Ready if self.never_asks && !self.allowed => {
                Some("Let this bot’s agent work without asking first, in Settings › Models.")
            }
            AgentState::Ready => None,
        }
    }

    /// Whether it works for a bot whose owner has chosen nothing and added no model. It has to be
    /// certain that it works, that it asks, and that nobody pays for each answer.
    pub fn works_unchosen(&self) -> bool {
        self.can_only_read && self.subscribed && !self.never_asks && self.refusal().is_none()
    }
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

/// Who added an MCP server, and so where it is taken away.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum McpOwner {
    #[default]
    User,
    /// The plugin of this name.
    Plugin(SharedString),
    /// A service under Apps.
    App,
}

/// A tool as its server describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpTool {
    pub name: SharedString,
    pub about: SharedString,
}

/// Why a server did not say which tools it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpProblem {
    /// It wants a token or a sign-in, or refused the one it got.
    SignIn,
    Unreachable,
    Other,
}

/// What the last look at a server found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpState {
    Checking,
    Ready(Vec<McpTool>),
    Failed(McpProblem),
}

/// A look at one server. It counts for the address it was made at only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpLook {
    pub url: SharedString,
    pub ticket: u64,
    pub state: McpState,
}

/// Desktop MCP server entry carrying desktop-only `RemoteApprover` `AlwaysAllow` policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerRecord {
    pub id: SharedString,
    pub name: SharedString,
    pub url: SharedString,
    pub owner: McpOwner,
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
}

/// Primary desktop workbench navigation sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesktopTab {
    Abilities,
    Connections,
    General,
    Messaging,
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
    /// The coding agents in the user's own terminals.
    #[cfg(target_os = "macos")]
    Code,
}

impl DesktopTab {
    /// Whether the page belongs to the settings, with their own sidebar and nothing beside it.
    pub const fn in_settings(self) -> bool {
        match self {
            Self::Chat | Self::Team => false,
            #[cfg(target_os = "macos")]
            Self::Code => false,
            _ => true,
        }
    }

    pub const ALL: [Self; 15] = [
        Self::Chat,
        Self::Team,
        Self::General,
        Self::Abilities,
        Self::Connections,
        Self::Messaging,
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
            Self::Messaging => "messaging",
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
            #[cfg(target_os = "macos")]
            Self::Code => "code",
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Abilities => "sliders-horizontal",
            Self::Connections => "link-2",
            Self::General => "settings",
            Self::Messaging => "send",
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
            #[cfg(target_os = "macos")]
            Self::Code => "square-terminal",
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
