//! Live desktop runtime binding [`crate::bridge::PersonalHostBridge`] to [`crate::store::BokiStore`]
//! on a single FIFO background worker thread.

use crate::store::{BrainOffer, BrainRequest};
use byok_device::worker::{BrainAction, BrainStatus};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use byok_device::identity::Secrets;
use byok_kernel::TenantId;
use byok_platform::key_store::{KeyStore, KeyStoreError};
use byok_remote::{LanDirectConfig, RelayConnectionState, RouteKind};
use nsh_core::prelude::*;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use crate::bridge::{
    BridgeError, FileSecrets, HostAccountLoginSnapshot, HostUiSnapshot, PersonalHostBridge,
    PersonalHostConfig, RuntimeSource, SharedSecrets, desktop_identity,
};
use crate::desktop::browser::host::Browsers;
use crate::startup_keys::{Ask, StartupKeys, request_access};
use crate::store::{
    AccountLoginUiState, AccountRecord, ApprovalChoice, ApprovalTier, BokiState, BokiStore, Done,
    HostReceipt, HostStopped, LiveStep, Lookup, McpAllowlistEntry, McpProblem, McpServerRecord,
    McpState, MessageAuthor, MessageItem, MessageKey, NeedsYouReason, PairedPhone, PendingApproval,
    PendingRequestStatus, PluginRecord, ProviderDraft, ProviderModel, ProviderPreset,
    ProviderRecord, ReceiptReply, RelayUiState, RequestKey, SkillRecord, StartHelp, StoreBackend,
    ThreadKind, ThreadStatus, ThreadSummary, TodoItem, TurnId,
};
use crate::tasks::{Answer, TaskCommand, TaskDone, TaskError, TaskQuery, TaskView};

struct TempRootGuard(PathBuf);

impl Drop for TempRootGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

enum DesktopCmd {
    Connection(crate::connectors::Provider, crate::connectors::Action),
    Messenger(byok_channels::chat::App, crate::messenger::Command),
    Wechat(crate::wechat::Command),
    Maintenance(crate::store::MaintenanceLockState),
    Suggestions(bool),
    CheckUpdate,
    Memory(String, String),
    KeepFiles(String, Vec<PathBuf>, crate::store::KeptFiles),
    Board(crate::board::BoardAction),
    TaskCommand(TaskCommand, Answer<TaskDone>),
    Tasks(TaskQuery, Answer<TaskView>),
    CodeRecovery(Answer<Vec<crate::managed::Active>>),
    MayBegin(Answer<Option<crate::tasks::Switch>>),
    WaitingCode(Answer<Vec<crate::managed::Waiting>>),
    ReviewRecovery(
        crate::managed::ReviewRecovery,
        Answer<Option<crate::managed::ReviewHandle>>,
    ),
    Manage(
        String,
        u64,
        crate::managed::Action,
        Answer<Option<crate::managed::Report>>,
    ),
    Work(
        String,
        crate::managed::WorkAction,
        Answer<crate::managed::Work>,
    ),
    #[cfg(target_os = "macos")]
    Screenshot(
        String,
        Option<String>,
        bool,
        Answer<Option<crate::managed::Picture>>,
    ),
    CheckOutput(String, String, Answer<String>),
    ProjectRules(String, Answer<crate::tasks::StoredRules>),
    SearchCodeTasks(Answer<Vec<crate::tasks::TaskSearchItem>>),
    ProjectRemotes(String, Answer<Vec<String>>),
    PreviewProject(
        String,
        Option<String>,
        Option<String>,
        Answer<crate::tasks::Project>,
    ),
    Shutdown(tokio::sync::oneshot::Sender<()>),
    SetRemoteEnabled(bool),
    SetTunnelUrl(String),
    SetRelayUrl(String),
    SetRelayEnabled(bool),
    ResumeRelay,
    SetLanDirectEnabled(bool),
    SetManualTailnetAddr(String),
    MintPairingQr,
    RevokePhone(String),
    SetAccountPaused {
        runtime: String,
        id: String,
        paused: bool,
    },
    RenameAccount {
        runtime: String,
        id: String,
        label: String,
    },
    DeleteAccount {
        runtime: String,
        id: String,
    },
    StartAccountLogin {
        runtime: String,
        account_id: Option<String>,
        label: Option<String>,
    },
    SubmitAccountLoginCode(Zeroizing<String>),
    CancelAccountLogin,
    RefreshAccountQuota {
        runtime: String,
        account_id: Option<String>,
    },
    SaveProvider(ProviderDraft, Zeroizing<String>),
    ListProviderPresets,
    ListProviderModels(ProviderDraft, Zeroizing<String>, u64),
    RemoveProvider(String),
    LookForAgents,
    BrainMaintenance(BrainRequest),
    ReadChats(Vec<String>),
    AllowAgent {
        id: String,
        may: bool,
    },
    PinSkill {
        id: String,
        path: String,
    },
    RemoveSkill(String),
    InstallPlugin(String),
    RemovePlugin(String),
    AddRemoteMcp {
        name: String,
        url: String,
        bearer_token: Option<Zeroizing<String>>,
        done: Done,
    },
    SetMcpToken(String, Zeroizing<String>, Done),
    ListMcpTools(String, u64),
    RemoveRemoteMcp(String),
    AllowMcpTool {
        server_url: String,
        tool_name: String,
    },
    RevokeMcpTool {
        server_url: String,
        tool_name: String,
    },
    SendMessage {
        thread_id: String,
        request_key: RequestKey,
        message_key: MessageKey,
        text: String,
        now_ms: u64,
    },
    DecideApproval {
        thread_id: String,
        approval_id: String,
        approve: bool,
        choice_label: String,
        desktop_always_allow: bool,
    },
    CancelTurn {
        thread_id: String,
        turn_id: String,
    },
}

enum DesktopUpdate {
    Connection(crate::connectors::Provider, crate::connectors::State, bool),
    Messenger(crate::messenger::States),
    Wechat(crate::wechat::State),
    Progress(crate::bridge::HostProgress),
    Stopped(HostStopped),
    Maintenance(crate::store::MaintenanceLockState),
    Restart,
    Memory(crate::store::MemoryView),
    Board(Result<(String, Box<HostUiSnapshot>), String>),
    Snapshot(Box<HostUiSnapshot>),
    Inbox(Vec<byok_bot_collaboration::rules::OutboxItem>),
    Receipt(HostReceipt),
    Notice(Option<String>),
    BrainOffer(String, BrainOffer),
    BrainChecked(bool),
    BrainChanged(Result<String, ()>),
    ProviderPresets(Lookup<Vec<ProviderPreset>>),
    ProviderModels(u64, Lookup<Vec<ProviderModel>>),
    McpTools(u64, McpState),
    AlwaysAllowEnabled,
}

/// The data directory of an installed Boki. A test of `nsh test` has one of its own too, in the
/// temporary directory: such a Boki must not open the person's keychain or their `hc`.
pub(crate) fn installed_data_dir() -> Option<PathBuf> {
    let temporary = std::path::absolute(std::env::temp_dir()).ok()?;
    data_dir().filter(|dir| !dir.starts_with(temporary))
}

fn allocate_storage_root() -> (PathBuf, Option<TempRootGuard>, bool) {
    if let Some(dir) = installed_data_dir() {
        let path = dir.join("wire-v10").join("personal-host");
        let _ = std::fs::create_dir_all(&path);
        let canonical = path.canonicalize().unwrap_or(path);
        return (canonical, None, true);
    }
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("boki-desktop-{}-{seq}", std::process::id()));
    let _ = std::fs::create_dir_all(&path);
    let canonical = path.canonicalize().unwrap_or(path);
    (canonical.clone(), Some(TempRootGuard(canonical)), false)
}

fn apply_progress(store: BokiStore, progress: crate::bridge::HostProgress) {
    let live_steps = progress
        .steps
        .into_iter()
        .map(|s| LiveStep {
            seq: s.seq,
            turn_id: TurnId::new(s.turn_id),
            summary: SharedString::from(s.summary),
            detail: s.detail.map(SharedString::from),
        })
        .collect();

    let todos_by_turn = progress
        .todos
        .into_iter()
        .map(|(k, items)| {
            (
                TurnId::new(k),
                items
                    .into_iter()
                    .map(|i| TodoItem {
                        id: SharedString::from(i.id),
                        label: SharedString::from(i.label),
                        done: i.done,
                    })
                    .collect(),
            )
        })
        .collect();

    store.progress.set(crate::store::Progress {
        live_steps,
        todos_by_turn,
    });
}
fn apply_host_snapshot_to_state(store: BokiStore, state: &mut BokiState, snap: HostUiSnapshot) {
    state.board = snap.board;
    let threads: Vec<ThreadSummary> = snap
        .threads
        .into_iter()
        .map(|t| ThreadSummary {
            id: SharedString::from(t.id),
            title: SharedString::from(t.title),
            subtitle: SharedString::from(t.subtitle),
            kind: if t.is_main {
                ThreadKind::Main
            } else {
                ThreadKind::Task
            },
            status: match t.status_slug.as_str() {
                "needs_you" => ThreadStatus::NeedsYou,
                "working" => ThreadStatus::Working,
                "ready_for_review" => ThreadStatus::ReadyForReview,
                "waiting" => ThreadStatus::Waiting,
                "resolved" => ThreadStatus::Resolved,
                "failed" => ThreadStatus::Failed,
                "blocked" => ThreadStatus::Blocked,
                "offline" => ThreadStatus::Offline,
                _ => ThreadStatus::Idle,
            },
            needs_you_reason: t.needs_you_reason.as_deref().and_then(|r| match r {
                "question" => Some(NeedsYouReason::Question),
                "card" => Some(NeedsYouReason::Card),
                "tool_approval" => Some(NeedsYouReason::ToolApproval),
                _ => None,
            }),
            review_seq: t.review_seq,
            unread: t.unread,
            active_turn_id: t.active_turn_id.map(TurnId::new),
            runtime_label: SharedString::from(t.runtime_label),
            tool_gate_supported: t.tool_gate_supported,
        })
        .collect();

    let mut messages: Vec<MessageItem> = snap
        .messages
        .into_iter()
        .map(|m| MessageItem {
            key: MessageKey::new(m.key),
            thread_id: SharedString::from(m.thread_id),
            request_key: m.request_key.map(RequestKey::new),
            turn_id: m.turn_id.map(TurnId::new),
            author: match m.author_kind.as_str() {
                "owner" => MessageAuthor::Owner,
                "system" => MessageAuthor::System,
                _ => MessageAuthor::Assistant,
            },
            text: SharedString::from(m.text),
            delivery_note: m.delivery_note.map(SharedString::from),
            entry_animated: true,
            coalesced: m.coalesced,
        })
        .collect();

    // Preserve any local unsettled owner bubbles until the HostReceipt returns.
    for req in &state.pending_requests {
        let awaiting = matches!(
            req.status,
            PendingRequestStatus::InFlight | PendingRequestStatus::Retrying
        );
        if awaiting && !messages.iter().any(|m| m.key == req.message_key) {
            messages.push(MessageItem {
                key: req.message_key.clone(),
                thread_id: req.thread_id.clone(),
                request_key: Some(req.request_key.clone()),
                turn_id: None,
                author: MessageAuthor::Owner,
                text: req.text.clone(),
                delivery_note: Some("Awaiting receipt".into()),
                entry_animated: true,
                coalesced: false,
            });
        }
    }

    let mut pending_approvals = HashMap::new();
    for a in snap.pending_approvals {
        pending_approvals.insert(
            SharedString::from(a.thread_id),
            PendingApproval {
                approval_id: SharedString::from(a.approval_id),
                attempt_id: SharedString::from(a.attempt_id),
                turn_id: TurnId::new(a.turn_id),
                tier: ApprovalTier::ToolGate,
                reason: NeedsYouReason::ToolApproval,
                actor: SharedString::from(a.actor),
                target: SharedString::from(a.target),
                impact: SharedString::from(a.impact),
                tool_name: a.tool_name.map(SharedString::from),
                choices: [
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
                        label: "Always allow".into(),
                        approve: true,
                        desktop_only: true,
                    },
                ]
                .into_iter()
                .filter(|choice| a.may_always_allow || !choice.desktop_only)
                .collect(),
                allow_always_on_desktop: a.may_always_allow,
            },
        );
    }

    let prev_active = state.active_thread_id.clone();
    let next_active = if !prev_active.is_empty() && threads.iter().any(|t| t.id == prev_active) {
        prev_active
    } else {
        threads
            .iter()
            .find(|t| t.kind == ThreadKind::Main)
            .map(|t| t.id.clone())
            .unwrap_or_default()
    };

    state.threads = threads;
    state.active_thread_id = next_active;
    state.messages = messages.into();
    state.pending_approvals = pending_approvals;
    apply_progress(
        store,
        crate::bridge::HostProgress {
            steps: snap.live_steps,
            todos: snap.todos_by_turn,
        },
    );
    state.tray_ready = true;
    state.host_stopped = None;
    state.host_port_count = snap.pairing.host_port_count;
    state.pairing.listener_enabled = snap.pairing.listener_enabled;
    state.pairing.bind_addr = SharedString::from(snap.pairing.bind_addr);
    state.pairing.pairing_uri = snap.pairing.pairing_uri.map(SharedString::from);
    state.pairing.qr_expires_in_secs = snap.pairing.qr_expires_in_secs;
    state.relay_enabled = snap.pairing.relay_enabled;
    state.relay_state = match snap.pairing.relay_state {
        RelayConnectionState::Disabled => RelayUiState::Disabled,
        RelayConnectionState::Connecting => RelayUiState::Connecting,
        RelayConnectionState::Connected { room_url } => RelayUiState::Connected {
            room_url: SharedString::from(room_url),
        },
        RelayConnectionState::Superseded => RelayUiState::Superseded,
        RelayConnectionState::Offline { reason } => RelayUiState::Offline {
            reason: SharedString::from(reason),
        },
    };
    state.lan_direct_enabled = snap.pairing.lan_direct_enabled;
    state.discovered_routes = snap
        .pairing
        .discovered_routes
        .into_iter()
        .map(|r| {
            let kind = match r.kind {
                RouteKind::Tailnet => "Tailnet",
                RouteKind::Lan => "LAN",
                RouteKind::Ipv6 => "IPv6",
            };
            SharedString::from(format!("{} ({kind})", r.addr))
        })
        .collect();
    state.paired_phones = snap
        .paired_phones
        .into_iter()
        .map(|p| PairedPhone {
            phone_id: SharedString::from(p.phone_id),
            device_name: SharedString::from(p.device_name),
            paired_at: SharedString::from(p.paired_at),
            last_seen: SharedString::from(p.last_seen),
            revoked: p.revoked,
        })
        .collect();
    state.accounts = snap
        .accounts
        .into_iter()
        .map(|a| AccountRecord {
            id: SharedString::from(a.id),
            runtime: SharedString::from(a.runtime),
            display_name: SharedString::from(a.display_name),
            active: a.active,
            paused: a.paused,
            verification_required: a.verification_required,
            look_again: a.look_again,
            is_default: a.is_default,
            host_state: SharedString::from(a.host_state),
            supports_login: a.supports_login,
            supports_quota_probe: a.supports_quota_probe,
            quota: a.quota,
        })
        .collect();
    state.supported_account_runtimes = snap
        .supported_account_runtimes
        .into_iter()
        .map(SharedString::from)
        .collect();
    state.account_login = match snap.account_login {
        HostAccountLoginSnapshot::Idle => AccountLoginUiState::Idle,
        HostAccountLoginSnapshot::Running {
            runtime,
            account_id,
            url,
            user_code,
            needs_code,
            code_submitted,
        } => AccountLoginUiState::Running {
            runtime: SharedString::from(runtime),
            account_id: account_id.map(SharedString::from),
            url: url.map(SharedString::from),
            user_code: user_code.map(SharedString::from),
            needs_code,
            code_submitted,
        },
        HostAccountLoginSnapshot::Completed {
            runtime,
            account_id,
            summary,
        } => AccountLoginUiState::Completed {
            runtime: SharedString::from(runtime),
            account_id: SharedString::from(account_id),
            summary: SharedString::from(summary),
        },
        HostAccountLoginSnapshot::Failed { runtime, message } => AccountLoginUiState::Failed {
            runtime: SharedString::from(runtime),
            message: SharedString::from(message),
        },
    };
    state.providers = snap
        .providers
        .into_iter()
        .map(|p| {
            let enabled = !matches!(p.key_state, crate::store::ProviderKeyState::Missing);
            ProviderRecord {
                profile_hash: p.profile_hash.into(),
                id: SharedString::from(p.name.clone()),
                name: SharedString::from(p.name),
                protocol: SharedString::from(p.protocol),
                base_url: SharedString::from(p.base_url),
                model: SharedString::from(p.model),
                key_state: p.key_state,
                enabled,
                answer_limit: (p.output_tokens != crate::bridge::DEFAULT_OUTPUT_TOKENS)
                    .then_some(p.output_tokens),
            }
        })
        .collect();
    state.agents = snap.agents;
    state.looking_for_agents = snap.looking_for_agents;
    state.skills = snap
        .skills
        .into_iter()
        .map(|s| {
            let scope = format!("{} files · {}", s.files, s.digest);
            SkillRecord {
                id: SharedString::from(s.id),
                name: SharedString::from(s.name),
                description: SharedString::from(s.description),
                files: s.files,
                digest: SharedString::from(s.digest),
                enabled: true,
                scope: SharedString::from(scope),
            }
        })
        .collect();
    state.plugins = snap
        .plugins
        .into_iter()
        .map(|p| PluginRecord {
            id: SharedString::from(p.name.clone()),
            name: SharedString::from(p.name),
            enabled: true,
            version: SharedString::from(p.version),
            skill_count: p.skill_count,
            mcp_count: p.mcp_count,
            diagnostics: p.diagnostics.into_iter().map(SharedString::from).collect(),
        })
        .collect();
    let mcp_allowlist: Vec<McpAllowlistEntry> = snap
        .mcp_allowlist
        .into_iter()
        .map(|e| McpAllowlistEntry {
            server_url: SharedString::from(e.server_url),
            tool_name: SharedString::from(e.tool_name),
        })
        .collect();
    state.mcp_servers = snap
        .mcp_servers
        .into_iter()
        .map(|srv| {
            let url = SharedString::from(srv.url);
            let allowed = mcp_allowlist.iter().any(|entry| entry.server_url == url);
            let secret_note = if srv.has_secret {
                "token saved"
            } else {
                "no token"
            };
            let transport_note =
                SharedString::from(format!("{} · {secret_note}", srv.auth_summary));
            McpServerRecord {
                id: SharedString::from(srv.id),
                name: SharedString::from(srv.name),
                url,
                owner: srv.owner,
                auth_summary: SharedString::from(srv.auth_summary),
                has_secret: srv.has_secret,
                enabled: true,
                always_allow_desktop_only: allowed,
                transport_note,
            }
        })
        .collect();
    let servers = &state.mcp_servers;
    state
        .mcp_looks
        .retain(|id, look| servers.iter().any(|m| m.id == *id && m.url == look.url));
    state.mcp_allowlist = mcp_allowlist;
}

struct DesktopHostBackend {
    store: BokiStore,
    owner: Owner,
    tx: mpsc::UnboundedSender<DesktopCmd>,
}

impl StoreBackend for DesktopHostBackend {
    fn maintenance(&self, next: crate::store::MaintenanceLockState) {
        let _ = self.tx.send(DesktopCmd::Maintenance(next));
    }
    fn connection(&self, p: crate::connectors::Provider, op: crate::connectors::Action) {
        if self.tx.send(DesktopCmd::Connection(p, op)).is_err() {
            self.store
                .set_notice(Some("Boki has stopped. Quit and open it again.".into()))
        }
    }
    fn messenger(&self, app: byok_channels::chat::App, cmd: crate::messenger::Command) {
        if self.tx.send(DesktopCmd::Messenger(app, cmd)).is_err() {
            self.store
                .set_notice(Some("Boki has stopped. Quit and open it again.".into()))
        }
    }
    fn wechat(&self, cmd: crate::wechat::Command) {
        if self.tx.send(DesktopCmd::Wechat(cmd)).is_err() {
            self.store
                .set_notice(Some("Boki has stopped. Quit and open it again.".into()))
        }
    }
    fn set_suggestions(&self, enabled: bool) {
        let _ = self.tx.send(DesktopCmd::Suggestions(enabled));
    }
    fn check_update(&self) {
        let _ = self.tx.send(DesktopCmd::CheckUpdate);
    }
    fn start_again(&self) {
        if self.owner.is_live() {
            self.owner.run(|| attach_backend(self.store, true));
        }
    }
    fn read_memory(&self, bot: String, query: String) {
        let _ = self.tx.send(DesktopCmd::Memory(bot, query));
    }
    fn keep_files(&self, thread: String, files: Vec<PathBuf>, kept: crate::store::KeptFiles) {
        // Whoever waits hears it when nobody takes this.
        let _ = self.tx.send(DesktopCmd::KeepFiles(thread, files, kept));
    }
    fn board_action(&self, a: crate::board::BoardAction) {
        if self.tx.send(DesktopCmd::Board(a)).is_err() {
            self.store.update(|s| {
                s.board_busy = false;
                s.board_reply = Some(Err("Boki has stopped. Quit and open it again.".to_owned()))
            });
        }
    }
    fn search_code_tasks(&self, answer: Answer<Vec<crate::tasks::TaskSearchItem>>) {
        let _ = self.tx.send(DesktopCmd::SearchCodeTasks(answer));
    }

    fn project_remotes(&self, folder: String, answer: Answer<Vec<String>>) {
        let _ = self.tx.send(DesktopCmd::ProjectRemotes(folder, answer));
    }

    fn preview_project(
        &self,
        folder: String,
        remote: Option<String>,
        target: Option<String>,
        answer: Answer<crate::tasks::Project>,
    ) {
        let _ = self
            .tx
            .send(DesktopCmd::PreviewProject(folder, remote, target, answer));
    }
    fn active_code_tasks(&self, answer: Answer<Vec<crate::managed::Active>>) {
        let _ = self.tx.send(DesktopCmd::CodeRecovery(answer));
    }
    fn may_begin(&self, answer: Answer<Option<crate::tasks::Switch>>) {
        let _ = self.tx.send(DesktopCmd::MayBegin(answer));
    }
    fn waiting_code_tasks(&self, answer: Answer<Vec<crate::managed::Waiting>>) {
        let _ = self.tx.send(DesktopCmd::WaitingCode(answer));
    }
    fn review_recovery(
        &self,
        action: crate::managed::ReviewRecovery,
        answer: Answer<Option<crate::managed::ReviewHandle>>,
    ) {
        let _ = self.tx.send(DesktopCmd::ReviewRecovery(action, answer));
    }
    fn manage(
        &self,
        task: String,
        revision: u64,
        action: crate::managed::Action,
        answer: Answer<Option<crate::managed::Report>>,
    ) {
        let _ = self
            .tx
            .send(DesktopCmd::Manage(task, revision, action, answer));
    }
    fn work(
        &self,
        task: String,
        action: crate::managed::WorkAction,
        answer: Answer<crate::managed::Work>,
    ) {
        let _ = self.tx.send(DesktopCmd::Work(task, action, answer));
    }
    #[cfg(target_os = "macos")]
    fn screenshot(
        &self,
        task: String,
        evidence: Option<String>,
        original: bool,
        answer: Answer<Option<crate::managed::Picture>>,
    ) {
        let _ = self
            .tx
            .send(DesktopCmd::Screenshot(task, evidence, original, answer));
    }
    fn check_output(&self, task: String, evidence: String, answer: Answer<String>) {
        let _ = self
            .tx
            .send(DesktopCmd::CheckOutput(task, evidence, answer));
    }
    fn project_rules(&self, project: String, answer: Answer<crate::tasks::StoredRules>) {
        let _ = self.tx.send(DesktopCmd::ProjectRules(project, answer));
    }
    fn task_command(&self, command: TaskCommand, answer: Answer<TaskDone>) {
        let _ = self.tx.send(DesktopCmd::TaskCommand(command, answer));
    }
    fn tasks(&self, query: TaskQuery, answer: Answer<TaskView>) {
        let _ = self.tx.send(DesktopCmd::Tasks(query, answer));
    }
    fn shutdown(&self) -> Option<tokio::sync::oneshot::Receiver<()>> {
        let (done, stopped) = tokio::sync::oneshot::channel();
        self.tx.send(DesktopCmd::Shutdown(done)).ok()?;
        Some(stopped)
    }

    fn send_owner_message(
        &self,
        thread_id: &str,
        body: &str,
        now_ms: u64,
        from_mobile: bool,
    ) -> Result<(RequestKey, MessageKey), SharedString> {
        if self.tx.is_closed() {
            return Err("Boki has stopped. Quit and open it again.".into());
        }
        let mut out = Err(SharedString::from("not run"));
        self.store.update(|s| {
            out = s
                .send_owner_message(thread_id, body, now_ms, from_mobile)
                .map_err(SharedString::from);
        });
        let (request_key, message_key) = out?;
        if self
            .tx
            .send(DesktopCmd::SendMessage {
                thread_id: thread_id.to_owned(),
                request_key: request_key.clone(),
                message_key: message_key.clone(),
                text: body.trim().to_owned(),
                now_ms,
            })
            .is_err()
        {
            self.store.apply_receipt(HostReceipt {
                request_key,
                reply: ReceiptReply::Rejected {
                    reason: "Boki has stopped. Quit and open it again.".into(),
                },
            });
            return Err("Boki has stopped. Quit and open it again.".into());
        }
        Ok((request_key, message_key))
    }

    fn decide_approval(
        &self,
        thread_id: &str,
        approval_id: &str,
        choice_id: &str,
        from_mobile: bool,
    ) -> Result<(), SharedString> {
        let (approve, choice_label, desktop_always_allow) = self.store.read_untracked(|s| {
            if s.maintenance_lock.blocks_mutations() {
                return Err(SharedString::from(
                    "Boki is updating. Try again in a moment.",
                ));
            }
            let Some(approval) = s.pending_approvals.get(thread_id) else {
                return Err(SharedString::from("This question was already answered."));
            };
            if approval.approval_id.as_ref() != approval_id {
                return Err(SharedString::from("This question was already answered."));
            }
            let Some(choice) = approval.choices.iter().find(|c| c.id.as_ref() == choice_id) else {
                return Err(SharedString::from("This question was already answered."));
            };
            if from_mobile && choice.desktop_only {
                return Err(SharedString::from(
                    "That can only be done on your computer.",
                ));
            }
            Ok((
                choice.approve,
                choice.label.to_string(),
                choice.desktop_only,
            ))
        })?;
        let _ = self.tx.send(DesktopCmd::DecideApproval {
            thread_id: thread_id.to_owned(),
            approval_id: approval_id.to_owned(),
            approve,
            choice_label,
            desktop_always_allow,
        });
        Ok(())
    }

    fn set_remote_listener_enabled(&self, enabled: bool) {
        let _ = self.tx.send(DesktopCmd::SetRemoteEnabled(enabled));
    }

    fn set_remote_tunnel_url(&self, url: SharedString) {
        let _ = self.tx.send(DesktopCmd::SetTunnelUrl(url.to_string()));
    }

    fn set_relay_url(&self, url: SharedString) {
        let _ = self.tx.send(DesktopCmd::SetRelayUrl(url.to_string()));
    }

    fn set_relay_enabled(&self, enabled: bool) {
        let _ = self.tx.send(DesktopCmd::SetRelayEnabled(enabled));
    }

    fn resume_relay(&self) {
        let _ = self.tx.send(DesktopCmd::ResumeRelay);
    }

    fn set_lan_direct_enabled(&self, enabled: bool) {
        let _ = self.tx.send(DesktopCmd::SetLanDirectEnabled(enabled));
    }

    fn set_manual_tailnet_addr(&self, addr: SharedString) {
        let _ = self
            .tx
            .send(DesktopCmd::SetManualTailnetAddr(addr.to_string()));
    }

    fn mint_new_pairing_qr(&self) -> Result<(), SharedString> {
        self.tx
            .send(DesktopCmd::MintPairingQr)
            .map_err(|_| SharedString::from("Boki isn’t ready yet."))
    }

    fn revoke_phone(&self, phone_id: &str) {
        let _ = self.tx.send(DesktopCmd::RevokePhone(phone_id.to_owned()));
    }

    fn set_account_paused(&self, runtime: &str, id: &str, paused: bool) {
        let _ = self.tx.send(DesktopCmd::SetAccountPaused {
            runtime: runtime.to_owned(),
            id: id.to_owned(),
            paused,
        });
    }

    fn rename_account(&self, runtime: &str, id: &str, label: &str) {
        let _ = self.tx.send(DesktopCmd::RenameAccount {
            runtime: runtime.to_owned(),
            id: id.to_owned(),
            label: label.to_owned(),
        });
    }

    fn delete_account(&self, runtime: &str, id: &str) {
        let _ = self.tx.send(DesktopCmd::DeleteAccount {
            runtime: runtime.to_owned(),
            id: id.to_owned(),
        });
    }

    fn start_account_login(&self, runtime: &str, account_id: Option<&str>, label: Option<&str>) {
        let _ = self.tx.send(DesktopCmd::StartAccountLogin {
            runtime: runtime.to_owned(),
            account_id: account_id.map(str::to_owned),
            label: label.map(str::to_owned),
        });
    }

    fn submit_account_login_code(&self, code: &str) {
        let _ = self
            .tx
            .send(DesktopCmd::SubmitAccountLoginCode(Zeroizing::new(
                code.to_owned(),
            )));
    }

    fn cancel_account_login(&self) {
        let _ = self.tx.send(DesktopCmd::CancelAccountLogin);
    }

    fn refresh_account_quota(&self, runtime: &str, account_id: Option<&str>) {
        let _ = self.tx.send(DesktopCmd::RefreshAccountQuota {
            runtime: runtime.to_owned(),
            account_id: account_id.map(str::to_owned),
        });
    }

    fn cancel_turn(&self, thread_id: &str, turn_id: &str) {
        let _ = self.tx.send(DesktopCmd::CancelTurn {
            thread_id: thread_id.to_owned(),
            turn_id: turn_id.to_owned(),
        });
    }

    fn save_provider(&self, draft: ProviderDraft, api_key: &str) {
        let key = Zeroizing::new(api_key.to_owned());
        let _ = self.tx.send(DesktopCmd::SaveProvider(draft, key));
    }

    fn list_provider_presets(&self) {
        let _ = self.tx.send(DesktopCmd::ListProviderPresets);
    }

    fn list_provider_models(&self, draft: ProviderDraft, api_key: &str, ticket: u64) {
        let key = Zeroizing::new(api_key.to_owned());
        let _ = self
            .tx
            .send(DesktopCmd::ListProviderModels(draft, key, ticket));
    }

    fn remove_provider(&self, name: &str) {
        let _ = self.tx.send(DesktopCmd::RemoveProvider(name.to_owned()));
    }

    fn read_chats(&self, threads: Vec<String>) {
        let _ = self.tx.send(DesktopCmd::ReadChats(threads));
    }

    fn brain_maintenance(&self, request: BrainRequest) {
        let _ = self.tx.send(DesktopCmd::BrainMaintenance(request));
    }

    fn look_for_agents(&self) {
        let _ = self.tx.send(DesktopCmd::LookForAgents);
    }

    fn allow_agent(&self, id: &str, may: bool) {
        let _ = self.tx.send(DesktopCmd::AllowAgent {
            id: id.to_owned(),
            may,
        });
    }

    fn pin_skill(&self, id: &str, path: &str) {
        let _ = self.tx.send(DesktopCmd::PinSkill {
            id: id.to_owned(),
            path: path.to_owned(),
        });
    }

    fn remove_skill(&self, id: &str) {
        let _ = self.tx.send(DesktopCmd::RemoveSkill(id.to_owned()));
    }

    fn install_plugin(&self, path: &str) {
        let _ = self.tx.send(DesktopCmd::InstallPlugin(path.to_owned()));
    }

    fn remove_plugin(&self, name: &str) {
        let _ = self.tx.send(DesktopCmd::RemovePlugin(name.to_owned()));
    }

    fn add_remote_mcp(&self, name: &str, url: &str, bearer_token: Option<&str>, done: Done) {
        let _ = self.tx.send(DesktopCmd::AddRemoteMcp {
            name: name.to_owned(),
            url: url.to_owned(),
            bearer_token: bearer_token
                .filter(|t| !t.trim().is_empty())
                .map(|t| Zeroizing::new(t.to_owned())),
            done,
        });
    }

    fn set_mcp_token(&self, id: &str, token: &str, done: Done) {
        let token = Zeroizing::new(token.to_owned());
        let _ = self
            .tx
            .send(DesktopCmd::SetMcpToken(id.to_owned(), token, done));
    }

    fn list_mcp_tools(&self, id: &str, ticket: u64) {
        let _ = self
            .tx
            .send(DesktopCmd::ListMcpTools(id.to_owned(), ticket));
    }

    fn remove_remote_mcp(&self, name: &str) {
        let _ = self.tx.send(DesktopCmd::RemoveRemoteMcp(name.to_owned()));
    }

    fn allow_mcp_tool(&self, server_url: &str, tool_name: &str) {
        let _ = self.tx.send(DesktopCmd::AllowMcpTool {
            server_url: server_url.to_owned(),
            tool_name: tool_name.to_owned(),
        });
    }

    fn revoke_mcp_tool(&self, server_url: &str, tool_name: &str) {
        let _ = self.tx.send(DesktopCmd::RevokeMcpTool {
            server_url: server_url.to_owned(),
            tool_name: tool_name.to_owned(),
        });
    }
}

/// Attaches a real SQLite-backed [`PersonalHostBridge`] onto `store` with zero TCP ports open
/// until the user explicitly toggles Mobile Remote on.
pub fn attach_desktop_backend(store: BokiStore) {
    attach_backend(store, false);
}

/// Where the Host keeps its data and its keys.
struct Place {
    root: PathBuf,
    keys: Box<dyn Fn() -> Result<Box<dyn Secrets>, KeyStoreError> + Send + Sync>,
    ask: Ask,
    runtimes: RuntimeSource,
    /// The installed application's own data, and not a run that leaves nothing behind.
    installed: bool,
    _temp: Option<TempRootGuard>,
}
impl Place {
    /// Beside the Host's own data, which the snapshot of an update copies whole.
    fn browser_dir(&self) -> PathBuf {
        if self.installed {
            self.root.with_file_name("browser")
        } else {
            self.root.join("browser")
        }
    }
    fn choose() -> Self {
        #[cfg(test)]
        if let Some(fixture) = use_context::<tests::Fixture>() {
            return fixture.place();
        }
        let (root, temp, installed) = allocate_storage_root();
        let secrets = root.join("secrets");
        Self {
            root,
            keys: if installed {
                Box::new(|| KeyStore::open().map(|keys| Box::new(keys) as Box<dyn Secrets>))
            } else {
                Box::new(move || {
                    FileSecrets::open(&secrets).map(|keys| Box::new(keys) as Box<dyn Secrets>)
                })
            },
            ask: Arc::new(request_access),
            runtimes: RuntimeSource::AutoWorker,
            installed,
            _temp: temp,
        }
    }
}

/// A Host that runs, its keys, and whether the last update was given up.
struct Running {
    bridge: Arc<PersonalHostBridge>,
    secrets: SharedSecrets,
    kept_version: bool,
}

fn stopped(why: impl Into<SharedString>, help: StartHelp) -> HostStopped {
    HostStopped {
        why: why.into(),
        help,
        trying: false,
    }
}

/// What to tell the person about keys that stay out of reach. `asked`: they were asked just now.
fn keys_refused(asked: bool) -> HostStopped {
    stopped(
        if cfg!(not(target_os = "macos")) {
            "This computer’s keychain is locked. Unlock it, then try again."
        } else if asked {
            "Boki still can’t open its key. Try again and choose Always Allow, not Allow."
        } else {
            "This copy of Boki needs your OK to use its key in the keychain. When your Mac asks, choose Always Allow. Your bots and chats are safe."
        },
        // Elsewhere the person unlocks the keychain themselves.
        if cfg!(target_os = "macos") {
            StartHelp::AllowKeys
        } else {
            StartHelp::TryAgain
        },
    )
}

async fn start_host(
    place: &Place,
    ask: bool,
    code: Option<crate::tasks::CoreSocket>,
) -> Result<Running, HostStopped> {
    let root = place.root.clone();
    let couldnt = |err: &dyn std::fmt::Display| {
        log::error!("The Host did not start: {err}");
        stopped(format!("Boki couldn’t start: {err}"), StartHelp::TryAgain)
    };
    let kept_version = match root.parent().filter(|_| place.installed) {
        Some(data) => crate::updates::recover(data).map_err(|err| {
            log::error!("The last update is unsettled: {err}");
            let why = err.to_string();
            let help = if why == crate::updates::MIXED {
                StartHelp::Quit
            } else {
                StartHelp::TryAgain
            };
            stopped(why, help)
        })?,
        None => false,
    };
    let keys = match (place.keys)() {
        Ok(inner) => Arc::new(StartupKeys::new(inner, place.ask.clone(), ask)),
        Err(KeyStoreError::NeedsUser) => return Err(keys_refused(ask)),
        Err(err) => {
            log::error!("Failed to open the key store: {err}");
            return Err(stopped(
                format!("Boki can’t open this computer’s keychain: {err}"),
                StartHelp::TryAgain,
            ));
        }
    };
    let secrets = SharedSecrets::new(keys.clone());
    let started = async {
        let (sign_key, host_keys) = desktop_identity(&secrets, &root).map_err(|err| match err {
            // These are whole sentences.
            BridgeError::HostKeys(why) => {
                log::error!("The Host has no usable identity: {why}");
                stopped(why, StartHelp::TryAgain)
            }
            err => couldnt(&err),
        })?;
        let tenant = TenantId::new("tenant-boki").map_err(|err| couldnt(&err))?;
        let _ = std::fs::create_dir_all(&root);
        let mut config = PersonalHostConfig::new(root.clone(), "boki-desktop", tenant)
            .with_runtime_source(place.runtimes.clone());
        // Not settled yet, perhaps: chats do not wait for it.
        if let Some(socket) = code {
            config = config.with_code_socket(socket);
        }
        match crate::bridge::discover_worker_descriptors(&config.runtime_source, &root).await {
            Ok(descriptors) if !descriptors.is_empty() => {
                config = config.with_account_descriptors(descriptors);
            }
            Ok(_) => {}
            Err(err) => {
                log::warn!("Skipping initial account descriptor discovery: {err}");
            }
        }
        let bridge = Arc::new(
            PersonalHostBridge::open(config, host_keys, sign_key, Box::new(secrets.clone()))
                .map_err(|err| couldnt(&err))?,
        );
        bridge.bootstrap_host().await.map_err(|err| couldnt(&err))?;
        Ok(bridge)
    }
    .await;
    match started {
        Ok(bridge) => {
            keys.finish();
            Ok(Running {
                bridge,
                secrets,
                kept_version,
            })
        }
        Err(_) if keys.denied() => Err(keys_refused(ask)),
        Err(why) => Err(why),
    }
}

/// Stops all that works on this computer's data, then swaps the application. `Err` when neither
/// version is whole, so that Boki must not start again.
async fn hand_over(
    bridge: Arc<PersonalHostBridge>,
    connectors: crate::connectors::Service,
    wechat: crate::wechat::Service,
    update: crate::updates::Prepared,
    root: &Path,
) -> std::io::Result<crate::updates::Outcome> {
    let quiet = tokio::time::timeout(Duration::from_secs(10), async {
        connectors.stop().await;
        wechat.stop().await;
        bridge.shutdown().await;
        // Something may still be on its way out with the database open.
        while Arc::strong_count(&bridge) > 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    drop(bridge);
    if quiet.is_err() {
        return Ok(update.give_up("The Host took too long to stop"));
    }
    update.finish(root)
}

/// `ask`: the system may ask the person about the keys, since they chose so.
fn attach_backend(store: BokiStore, ask: bool) {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<DesktopCmd>();
    let (upd_tx, mut upd_rx) = mpsc::unbounded_channel::<DesktopUpdate>();
    store.attach_backend(Rc::new(DesktopHostBackend {
        store,
        owner: Owner::current(),
        tx: cmd_tx.clone(),
    }));
    let place = Place::choose();
    #[cfg(target_os = "macos")]
    let code_feed = use_context::<crate::code::AccessFeed>();
    #[cfg(target_os = "macos")]
    let code_socket = code_feed.as_ref().map(crate::code::AccessFeed::socket);
    #[cfg(not(target_os = "macos"))]
    let code_socket = None;
    let browsers = Browsers::new(place.browser_dir());
    provide_context(browsers.clone());

    let task = spawn(async move {
        let worker_upd = upd_tx;
        let _worker = background(async move {
            let root = place.root.clone();
            let Running {
                bridge,
                secrets: shared_secrets,
                kept_version,
            } = match start_host(&place, ask, code_socket).await {
                Ok(running) => running,
                Err(why) => {
                    browsers.close().await;
                    let _ = worker_upd.send(DesktopUpdate::Stopped(why));
                    return;
                }
            };
            #[cfg(target_os = "macos")]
            let _monitor = code_feed.map(|feed| feed.monitor(bridge.code_dependencies()));
            let data = root.parent().map(Path::to_path_buf).unwrap_or_default();
            let opening = browsers.clone();
            tokio::spawn(async move { opening.open().await });
            let mut connectors = crate::connectors::Service::start(
                bridge.clone(),
                shared_secrets.clone(),
                root.clone(),
                browsers.clone(),
            );
            let head = bridge.inbox_head().await;
            let mut inbox = match (head, bridge.snapshot().await) {
                (Ok(head), Ok(snap)) => {
                    connectors.observe(&snap.board);
                    let _ = worker_upd.send(DesktopUpdate::Snapshot(Box::new(snap)));
                    head
                }
                (Err(err), _) | (_, Err(err)) => {
                    let _ = worker_upd.send(DesktopUpdate::Stopped(stopped(
                        format!("Boki couldn’t start: {err}"),
                        StartHelp::TryAgain,
                    )));
                    tokio::join!(bridge.shutdown(), browsers.close());
                    return;
                }
            };
            if kept_version {
                let message = crate::updates::NOT_UPDATED.into();
                let _ = worker_upd.send(DesktopUpdate::Maintenance(
                    crate::store::MaintenanceLockState::Failed { message },
                ));
            }
            let mut messenger = crate::messenger::Service::start(
                &bridge,
                shared_secrets.clone(),
                &crate::messenger::bundled(),
            );
            let mut messenger_open = true;
            let mut wechat = crate::wechat::Service::start(shared_secrets, root.clone());
            let mut wechat_open = true;
            let mut prepared = None::<crate::updates::Prepared>;
            // The search and the download of an update, beside all other work.
            let mut checking = tokio::task::JoinSet::new();
            let mut maintenance = None;
            let mut ws_rx = bridge.remote_handler().workspace_events();
            let mut stream_rx = bridge.remote_handler().progress_events();
            let mut remote_rx = bridge.remote_service().subscribe_changes();
            let mut relay_rx = bridge.subscribe_relay_state();
            let mut desktop_rx = bridge.subscribe_desktop_changes();
            let mut tunnel_url = String::new();
            let mut relay_url = String::new();
            let mut lan_direct_enabled = false;
            let mut manual_tailnet_addr = String::new();
            let mut auto_pair_on_relay_connect = false;
            let allow_loopback_relay = cfg!(debug_assertions);

            let build_lan_cfg = |enabled: bool, tailnet: &str| {
                let trimmed = tailnet.trim();
                LanDirectConfig {
                    enabled,
                    preferred_port: 0,
                    manual_tailnet_addr: (!trimmed.is_empty()).then(|| trimmed.to_owned()),
                }
            };

            loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        let Some(cmd) = cmd else {
                            messenger.stop().await;
                            tokio::join!(bridge.shutdown(), browsers.close());
                            break;
                        };
                        use crate::store::MaintenanceLockState as Lock;
                        if maintenance.is_some() && !matches!(cmd,DesktopCmd::Shutdown(_)|DesktopCmd::Maintenance(_)|DesktopCmd::Suggestions(_)){
                            if matches!(cmd, DesktopCmd::LookForAgents | DesktopCmd::ReadChats(_)) {
                                continue;
                            }
                            let notice="Boki is updating. Try again in a moment.";
                            let response=match cmd{
                                DesktopCmd::BrainMaintenance(BrainRequest::Check)=>DesktopUpdate::BrainChecked(false),
                                DesktopCmd::BrainMaintenance(_)=>DesktopUpdate::BrainChanged(Err(())),
                                DesktopCmd::Board(_)=>DesktopUpdate::Board(Err(notice.to_owned())),
                                DesktopCmd::SendMessage{request_key,..}=>DesktopUpdate::Receipt(HostReceipt{request_key,reply:ReceiptReply::Rejected{reason:notice.into()}}),
                                DesktopCmd::Memory(bot,query)=>DesktopUpdate::Memory(crate::store::MemoryView{bot,query,result:Some(Err(notice.into()))}),
                                DesktopCmd::ListProviderPresets=>DesktopUpdate::ProviderPresets(Lookup::Failed),
                                DesktopCmd::ListProviderModels(_,_,ticket)=>DesktopUpdate::ProviderModels(ticket,Lookup::Failed),
                                DesktopCmd::ListMcpTools(_,ticket)=>DesktopUpdate::McpTools(ticket,McpState::Failed(McpProblem::Other)),
                                DesktopCmd::AddRemoteMcp{done,..}|DesktopCmd::SetMcpToken(_,_,done)=>{
                                    let _=done.send(Err(notice.into()));
                                    continue;
                                }
                                DesktopCmd::SearchCodeTasks(answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::ProjectRemotes(_,answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::PreviewProject(_,_,_,answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::ReviewRecovery(_,answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::CodeRecovery(answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::MayBegin(answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::WaitingCode(answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::Manage(_,_,_,answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::Work(_,_,answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                #[cfg(target_os="macos")]
                                DesktopCmd::Screenshot(_,_,_,answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::CheckOutput(_,_,answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::ProjectRules(_,answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::TaskCommand(_,answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                DesktopCmd::Tasks(_,answer)=>{
                                    let _=answer.send(Err(TaskError::Updating));
                                    continue;
                                }
                                _=>DesktopUpdate::Notice(Some(notice.into())),
                            };
                            let _=worker_upd.send(response);
                            continue;
                        }
                        match cmd {
                            DesktopCmd::Connection(p,op)=>{
                                if connectors.tx.try_send((p,op)).is_err(){let _=worker_upd.send(DesktopUpdate::Connection(p,crate::connectors::State::Failed(crate::connectors::Problem::Cli),false));}
                                continue;
                            }
                            DesktopCmd::Messenger(app,cmd)=>{
                                if app==byok_channels::chat::App::WeChat && matches!(cmd,crate::messenger::Command::Guide|crate::messenger::Command::Connect) && !matches!(*wechat.state.borrow(),crate::wechat::State::Off){
                                    let _=worker_upd.send(DesktopUpdate::Notice(Some("Disconnect your personal WeChat first.".into())));
                                }else if !messenger.send(app,cmd){
                                    let _=worker_upd.send(DesktopUpdate::Notice(Some("Messaging is busy. Try again.".into())));
                                }
                                continue;
                            }
                            DesktopCmd::Wechat(cmd)=>{
                                if matches!(cmd,crate::wechat::Command::Connect) && messenger.state.borrow().get("wechat").is_some_and(|s|!s.status.is_empty()){
                                    let _=worker_upd.send(DesktopUpdate::Notice(Some("Disconnect the WeChat bot first.".into())));
                                    continue;
                                }
                                if wechat.tx.try_send(cmd).is_err(){
                                    let _=worker_upd.send(DesktopUpdate::Notice(Some("WeChat is busy. Try again.".into())));
                                }
                            }
                            DesktopCmd::Suggestions(enabled)=>{
                                if let Err(e)=bridge.set_suggestions(enabled).await{
                                    let _=worker_upd.send(DesktopUpdate::Notice(Some(e.to_string())));
                                }
                            }
                            DesktopCmd::CheckUpdate=>{
                                if checking.is_empty(){
                                    prepared=None;
                                    let upd=worker_upd.clone();
                                    checking.spawn(crate::updates::check(data.clone(),move|version|{
                                        let _=upd.send(DesktopUpdate::Maintenance(Lock::Downloading{version:version.to_owned().into()}));
                                    }));
                                }
                                continue;
                            }
                            DesktopCmd::Maintenance(Lock::Installing)=>{
                                let Some(update)=prepared.take() else{
                                    let _=worker_upd.send(DesktopUpdate::Maintenance(Lock::Failed{message:"There’s no update to install.".into()}));
                                    continue;
                                };
                                let guard=tokio::time::timeout(Duration::from_secs(10),bridge.pause_for_update()).await;
                                let idle=guard.is_ok() && bridge.snapshot().await.is_ok_and(|s|s.pending_approvals.is_empty() && s.threads.iter().all(|t|t.active_turn_id.is_none()));
                                if !idle{
                                    // The update stays ready for the next press.
                                    let version=update.version().to_owned().into();
                                    prepared=Some(update);
                                    let _=worker_upd.send(DesktopUpdate::Maintenance(Lock::ReadyForHandover{version}));
                                    let _=worker_upd.send(DesktopUpdate::Notice(Some("Let the running work finish first.".into())));
                                    continue;
                                }
                                nsh_core::restart::remember_program();
                                messenger.stop().await;
                                let next=match hand_over(bridge,connectors,wechat,update,&root).await{
                                    Ok(crate::updates::Outcome::Installed)=>DesktopUpdate::Restart,
                                    Ok(crate::updates::Outcome::Restored(reason))=>{
                                        log::warn!("The update was given up: {reason}");
                                        DesktopUpdate::Restart
                                    }
                                    Err(e)=>DesktopUpdate::Stopped(stopped(e.to_string(),StartHelp::Quit)),
                                };
                                browsers.close().await;
                                let _=worker_upd.send(next);
                                break;
                            }
                            DesktopCmd::Maintenance(state)=>{
                                if state.blocks_mutations(){
                                    if maintenance.is_none(){maintenance=Some(bridge.pause_for_update().await);}
                                }else{prepared=None;maintenance=None;}
                            }
                            DesktopCmd::Shutdown(done) => {
                                messenger.stop().await;
                                tokio::join!(bridge.shutdown(), browsers.close());
                                let _ = done.send(());
                                break;
                            }
                            DesktopCmd::SetRemoteEnabled(true) => {
                                if let Err(err) = bridge.enable_remote().await {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                } else if !tunnel_url.trim().is_empty() {
                                    match bridge.start_pairing(tunnel_url.trim()) {
                                        Ok(_) => {
                                            let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                        }
                                        Err(err) => {
                                            let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                        }
                                    }
                                }
                            }
                            DesktopCmd::SetRemoteEnabled(false) => {
                                bridge.disable_loopback().await;
                                let _ = worker_upd.send(DesktopUpdate::Notice(None));
                            }
                            DesktopCmd::SetTunnelUrl(url) => {
                                tunnel_url = url;
                                if bridge.remote_service().view().enabled && !tunnel_url.trim().is_empty() {
                                    match bridge.start_pairing(tunnel_url.trim()) {
                                        Ok(_) => {
                                            let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                        }
                                        Err(err) => {
                                            let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                        }
                                    }
                                }
                            }
                            DesktopCmd::SetRelayUrl(url) => {
                                relay_url = url;
                            }
                            DesktopCmd::SetRelayEnabled(true) => {
                                let trimmed = relay_url.trim();
                                if trimmed.is_empty() {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                                        "Add a relay address first.".to_owned(),
                                    )));
                                } else {
                                    match bridge.enable_relay(trimmed, allow_loopback_relay).await {
                                        Ok(rx) => {
                                            relay_rx = rx;
                                            auto_pair_on_relay_connect = true;
                                            if let RelayConnectionState::Connected { room_url } =
                                                relay_rx.borrow().clone()
                                                && tunnel_url.trim().is_empty()
                                            {
                                                auto_pair_on_relay_connect = false;
                                                if room_url.starts_with("https://") {
                                                    if let Err(err) = bridge.start_pairing(&room_url) {
                                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                                    }
                                                } else {
                                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                                                        "This relay has no web address your phone can open.".to_owned(),
                                                    )));
                                                }
                                            }
                                            let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                        }
                                        Err(err) => {
                                            auto_pair_on_relay_connect = false;
                                            let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                        }
                                    }
                                }
                            }
                            DesktopCmd::SetRelayEnabled(false) => {
                                auto_pair_on_relay_connect = false;
                                bridge.disable_relay().await;
                                relay_rx = bridge.subscribe_relay_state();
                                let _ = worker_upd.send(DesktopUpdate::Notice(None));
                            }
                            DesktopCmd::ResumeRelay => {
                                if let Err(err) = bridge.resume_relay() {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                } else {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                }
                            }
                            DesktopCmd::SetLanDirectEnabled(enabled) => {
                                lan_direct_enabled = enabled;
                                if enabled {
                                    match bridge
                                        .enable_lan_direct(build_lan_cfg(true, &manual_tailnet_addr))
                                        .await
                                    {
                                        Ok(_) => {
                                            let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                        }
                                        Err(err) => {
                                            lan_direct_enabled = false;
                                            let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                        }
                                    }
                                } else {
                                    bridge.disable_lan_direct().await;
                                    let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                }
                            }
                            DesktopCmd::SetManualTailnetAddr(addr) => {
                                manual_tailnet_addr = addr;
                                if lan_direct_enabled
                                    && let Err(err) = bridge
                                        .enable_lan_direct(build_lan_cfg(true, &manual_tailnet_addr))
                                        .await
                                {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            }
                            DesktopCmd::MintPairingQr => {
                                let loopback_on = bridge.remote_service().view().enabled;
                                let relay_room = match bridge.relay_state() {
                                    RelayConnectionState::Connected { room_url }
                                        if room_url.starts_with("https://") =>
                                    {
                                        Some(room_url)
                                    }
                                    _ => None,
                                };
                                let pair_target = if !tunnel_url.trim().is_empty()
                                    && (loopback_on
                                        || matches!(
                                            bridge.relay_state(),
                                            RelayConnectionState::Connected { .. }
                                        ))
                                {
                                    Some(tunnel_url.trim().to_owned())
                                } else {
                                    relay_room
                                };
                                if let Some(target) = pair_target {
                                    match bridge.start_pairing(&target) {
                                        Ok(_) => {
                                            let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                        }
                                        Err(err) => {
                                            let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                        }
                                    }
                                } else if !loopback_on {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                                        "Turn on a way for your phone to get here first."
                                            .to_owned(),
                                    )));
                                } else {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                                        "Add your web address first.".to_owned(),
                                    )));
                                }
                            }
                            DesktopCmd::RevokePhone(phone_id) => {
                                if let Err(err) = bridge.revoke_phone(&phone_id).await {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            }
                            DesktopCmd::SetAccountPaused {
                                runtime,
                                id,
                                paused,
                            } => match bridge.set_account_paused(&runtime, &id, paused) {
                                Ok(()) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                }
                                Err(err) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            },
                            DesktopCmd::RenameAccount { runtime, id, label } => {
                                match bridge.rename_account(&runtime, &id, &label) {
                                    Ok(()) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
                            }
                            DesktopCmd::DeleteAccount { runtime, id } => {
                                match bridge.delete_account(&runtime, &id) {
                                    Ok(()) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
                            }
                            DesktopCmd::StartAccountLogin {
                                runtime,
                                account_id,
                                label,
                            } => match bridge
                                .start_account_login(
                                    &runtime,
                                    account_id.as_deref(),
                                    label.as_deref(),
                                )
                                .await
                            {
                                Ok(()) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                }
                                Err(err) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            },
                            DesktopCmd::SubmitAccountLoginCode(code) => {
                                match bridge.submit_account_login_code(&code) {
                                    Ok(()) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
                            }
                            DesktopCmd::CancelAccountLogin => {
                                let _ = bridge.cancel_account_login();
                            }
                            DesktopCmd::RefreshAccountQuota {
                                runtime,
                                account_id,
                            } => {
                                let bridge_bg = Arc::clone(&bridge);
                                let upd_bg = worker_upd.clone();
                                tokio::spawn(async move {
                                    match bridge_bg
                                        .probe_account_quota(&runtime, account_id.as_deref())
                                        .await
                                    {
                                        // The account's row says it.
                                        Err(BridgeError::SignInChanged) => {}
                                        Ok(_) => {
                                            let _ = upd_bg.send(DesktopUpdate::Notice(None));
                                        }
                                        Err(err) => {
                                            let _ = upd_bg
                                                .send(DesktopUpdate::Notice(Some(err.to_string())));
                                        }
                                    }
                                });
                            }
                            DesktopCmd::SaveProvider(draft, key) => match bridge.save_provider_draft(&draft, &key) {
                                Ok(()) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                }
                                Err(err) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            },
                            DesktopCmd::ListProviderPresets => {
                                let (bridge, updates) = (Arc::clone(&bridge), worker_upd.clone());
                                tokio::spawn(async move {
                                    let found = looked_up("presets", bridge.provider_presets().await);
                                    let _ = updates.send(DesktopUpdate::ProviderPresets(found));
                                });
                            }
                            DesktopCmd::ListProviderModels(draft, key, ticket) => {
                                let (bridge, updates) = (Arc::clone(&bridge), worker_upd.clone());
                                tokio::spawn(async move {
                                    let found = looked_up("models", bridge.provider_models(&draft, &key).await);
                                    let _ = updates.send(DesktopUpdate::ProviderModels(ticket, found));
                                });
                            }
                            DesktopCmd::ReadChats(threads) => {
                                for thread in threads {
                                    if let Err(err) = bridge.read_chat(&thread).await {
                                        log::warn!("inbox: {err}");
                                    }
                                }
                                // What changed comes as any change of the Host's data does.
                                continue;
                            }
                            DesktopCmd::BrainMaintenance(request) => {
                                let (bridge, updates) = (Arc::clone(&bridge), worker_upd.clone());
                                tokio::spawn(async move {
                                    let _ = updates.send(maintain_brains(&bridge, request, &updates).await);
                                });
                                continue;
                            }
                            DesktopCmd::LookForAgents => {
                                if let Err(err) = bridge.look_for_agents() {
                                    log::warn!("agents: {err}");
                                }
                            }
                            DesktopCmd::AllowAgent { id, may } => {
                                let result = bridge.allow_agent(&id, may);
                                let _ = worker_upd.send(DesktopUpdate::Notice(result.err().map(|e| e.to_string())));
                            }
                            DesktopCmd::RemoveProvider(name) => {
                                match bridge.remove_provider(&name) {
                                    Ok(_) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
                            }
                            DesktopCmd::PinSkill { id, path } => {
                                match bridge.pin_skill(&id, std::path::Path::new(path.trim())) {
                                    Ok(()) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
                            }
                            DesktopCmd::RemoveSkill(id) => match bridge.remove_skill(&id) {
                                Ok(_) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                }
                                Err(err) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            },
                            DesktopCmd::InstallPlugin(path) => {
                                match bridge.install_plugin(std::path::Path::new(path.trim())) {
                                    Ok(diagnostics) => {
                                        let notice = if diagnostics.is_empty() {
                                            None
                                        } else {
                                            Some(format!(
                                                "Added, with problems: {}",
                                                diagnostics.join("; ")
                                            ))
                                        };
                                        let _ = worker_upd.send(DesktopUpdate::Notice(notice));
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
                            }
                            DesktopCmd::RemovePlugin(name) => match bridge.remove_plugin(&name) {
                                Ok(_) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                }
                                Err(err) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            },
                            DesktopCmd::AddRemoteMcp {
                                name,
                                url,
                                bearer_token,
                                done,
                            } => {
                                let token_ref = bearer_token.as_deref().map(String::as_str);
                                let result = bridge.add_remote_mcp(&name, &url, token_ref);
                                let _ = done.send(result.map_err(|e| crate::bridge::mcp_refusal(&e)));
                            }
                            DesktopCmd::SetMcpToken(id, token, done) => {
                                let result = bridge.set_mcp_token(&id, &token);
                                let _ = done.send(result.map_err(|e| crate::bridge::mcp_refusal(&e)));
                            }
                            DesktopCmd::ListMcpTools(id, ticket) => {
                                let (bridge, updates) = (Arc::clone(&bridge), worker_upd.clone());
                                tokio::spawn(async move {
                                    let found = bridge.mcp_tools(&id).await;
                                    let found = found.map_or_else(McpState::Failed, McpState::Ready);
                                    let _ = updates.send(DesktopUpdate::McpTools(ticket, found));
                                });
                            }
                            DesktopCmd::RemoveRemoteMcp(name) => {
                                match bridge.remove_remote_mcp(&name) {
                                    Ok(_) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
                            }
                            DesktopCmd::AllowMcpTool {
                                server_url,
                                tool_name,
                            } => match bridge.allow_mcp_tool(&server_url, &tool_name) {
                                Ok(()) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                }
                                Err(err) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            },
                            DesktopCmd::RevokeMcpTool {
                                server_url,
                                tool_name,
                            } => match bridge.revoke_mcp_tool(&server_url, &tool_name) {
                                Ok(_) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                }
                                Err(err) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            },
                            DesktopCmd::Memory(bot,query)=>{
                                let result=bridge.memory(&bot,&query).await.map_err(|e|e.to_string());
                                let _=worker_upd.send(DesktopUpdate::Memory(crate::store::MemoryView{bot,query,result:Some(result)}));
                            }
                            DesktopCmd::KeepFiles(thread, files, kept) => {
                                let _ = kept.send(bridge.keep_files(&thread, files).await);
                            }
                            DesktopCmd::Board(action)=>{
                                let result=match bridge.board_action(action).await {
                                    Ok(id)=>bridge.snapshot().await.map(|s|(id,Box::new(s))).map_err(|e|format!("Saved, but Boki couldn’t refresh: {e}")),
                                    Err(e)=>Err(refusal(&e.to_string())),
                                };
                                let _=worker_upd.send(DesktopUpdate::Board(result));
                            }
                            // Beside the loop: a folder on a slow disk holds up nobody else, and
                            // the snapshot below has nothing about tasks.
                            DesktopCmd::SearchCodeTasks(answer) => {
                                let bridge = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _ = answer.send(bridge.search_code_tasks().await);
                                });
                                continue;
                            }
                            DesktopCmd::ProjectRemotes(folder, answer) => {
                                let bridge = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _ = answer.send(bridge.project_remotes(&folder).await);
                                });
                                continue;
                            }
                            DesktopCmd::PreviewProject(folder, remote, target, answer) => {
                                let bridge = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _=answer.send(bridge.preview_project(&folder,remote.as_deref(),target.as_deref()).await);
                                });
                                continue;
                            }
                            DesktopCmd::ReviewRecovery(action,answer) => {
                                let _=answer.send(bridge.review_recovery(action));
                                continue;
                            }
                            DesktopCmd::MayBegin(answer) => {
                                let bridge=Arc::clone(&bridge);
                                tokio::spawn(async move{
                                    let _=answer.send(bridge.may_begin().await);
                                });
                                continue;
                            }
                            DesktopCmd::WaitingCode(mut answer) => {
                                let bridge=Arc::clone(&bridge);
                                tokio::spawn(async move{
                                    // The window has asked again since.
                                    let all=tokio::select!{
                                        all=bridge.waiting_code_tasks()=>all,
                                        ()=answer.closed()=>return,
                                    };
                                    let _=answer.send(all);
                                });
                                continue;
                            }
                            DesktopCmd::CodeRecovery(answer) => {
                                let bridge=Arc::clone(&bridge);
                                tokio::spawn(async move{
                                    let _=answer.send(bridge.active_code_tasks().await);
                                });
                                continue;
                            }
                            DesktopCmd::Manage(task, revision, action, answer) => {
                                let bridge = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _=answer.send(bridge.manage(&task,revision,action).await);
                                });
                                continue;
                            }
                            DesktopCmd::Work(task, action, answer) => {
                                let bridge = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _ = answer.send(bridge.work(&task, action).await);
                                });
                                continue;
                            }
                            #[cfg(target_os="macos")]
                            DesktopCmd::Screenshot(task,evidence,original,answer)=>{
                                let bridge=Arc::clone(&bridge);
                                tokio::spawn(async move{
                                    let _=answer.send(bridge.screenshot(&task,evidence.as_deref(),original).await);
                                });
                                continue;
                            }
                            DesktopCmd::CheckOutput(task, evidence, answer) => {
                                let bridge = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _ = answer.send(bridge.check_output(&task, &evidence).await);
                                });
                                continue;
                            }
                            DesktopCmd::ProjectRules(project, answer) => {
                                let bridge = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _ = answer.send(bridge.project_rules(&project).await);
                                });
                                continue;
                            }
                            DesktopCmd::TaskCommand(command, answer) => {
                                let bridge = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _ = answer.send(bridge.task_command(command).await);
                                });
                                continue;
                            }
                            DesktopCmd::Tasks(query, answer) => {
                                let bridge = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _ = answer.send(bridge.tasks(query).await);
                                });
                                continue;
                            }
                            DesktopCmd::SendMessage {
                                thread_id,
                                request_key,
                                message_key,
                                text,
                                now_ms,
                            } => {
                                let reply = match bridge
                                    .submit_owner_message(
                                        &thread_id,
                                        request_key.as_str(),
                                        Some(message_key.as_str()),
                                        &text,
                                        now_ms,
                                    )
                                    .await
                                {
                                    Ok(turn_id) => ReceiptReply::Turn(TurnId::new(turn_id)),
                                    Err(err) => ReceiptReply::Rejected {
                                        reason: SharedString::from(err.to_string()),
                                    },
                                };
                                let _ = worker_upd.send(DesktopUpdate::Receipt(HostReceipt {
                                    request_key,
                                    reply,
                                }));
                            }
                            DesktopCmd::DecideApproval {
                                thread_id,
                                approval_id,
                                approve,
                                choice_label,
                                desktop_always_allow,
                            } => {
                                match bridge
                                    .decide_thread_approval(&thread_id, &approval_id, approve, &choice_label)
                                    .await
                                {
                                    Ok(()) => {
                                        if desktop_always_allow {
                                            let _ = worker_upd.send(match bridge.always_allow() {
                                                Ok(()) => DesktopUpdate::AlwaysAllowEnabled,
                                                Err(err) => DesktopUpdate::Notice(Some(err.to_string())),
                                            });
                                        }
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
                            }
                            DesktopCmd::CancelTurn { thread_id, turn_id } => {
                                match bridge.cancel_turn(&thread_id, &turn_id).await {
                                    Ok(_) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
                            }
                        }
                        if let Ok(snap) = bridge.snapshot().await {
                            connectors.observe(&snap.board);
                            let _ = worker_upd.send(DesktopUpdate::Snapshot(Box::new(snap)));
                        }
                    }
                    Some(found)=checking.join_next(),if !checking.is_empty()=>{
                        use crate::store::MaintenanceLockState as Lock;
                        let next=match found.unwrap_or_else(|e|Err(std::io::Error::other(e))){
                            Ok(Some(update))=>{
                                let version=update.version().to_owned().into();
                                prepared=Some(update);
                                Lock::ReadyForHandover{version}
                            }
                            Ok(None)=>{
                                let _=worker_upd.send(DesktopUpdate::Notice(Some("Boki is up to date.".into())));
                                Lock::Unlocked
                            }
                            Err(e)=>{
                                let _=worker_upd.send(DesktopUpdate::Notice(Some(e.to_string())));
                                Lock::Unlocked
                            }
                        };
                        let _=worker_upd.send(DesktopUpdate::Maintenance(next));
                    }
                    Some((provider,state,saved))=connectors.rx.recv()=>{
                        let _=worker_upd.send(DesktopUpdate::Connection(provider,state,saved));
                    }
                    changed=messenger.state.changed(),if messenger_open=>{
                        messenger_open=changed.is_ok();
                        let _=worker_upd.send(DesktopUpdate::Messenger(messenger.state.borrow_and_update().clone()));
                    }
                    changed=wechat.state.changed(),if wechat_open=>{
                        wechat_open=changed.is_ok();
                        let _=worker_upd.send(DesktopUpdate::Wechat(wechat.state.borrow_and_update().clone()));
                    }
                    changed=stream_rx.changed()=>{
                        if changed.is_err(){break}
                        let _=worker_upd.send(DesktopUpdate::Progress(bridge.remote_handler().progress()));
                    }
                    changed = ws_rx.changed() => {
                        if changed.is_err() {
                            continue;
                        }
                        if let Ok(snap) = bridge.snapshot().await {
                            connectors.observe(&snap.board);
                            let _ = worker_upd.send(DesktopUpdate::Snapshot(Box::new(snap)));
                        }
                        match bridge.inbox_since(inbox).await {
                            Ok((head, items)) => {
                                inbox = head;
                                if !items.is_empty() {
                                    let _ = worker_upd.send(DesktopUpdate::Inbox(items));
                                }
                            }
                            Err(err) => log::warn!("inbox: {err}"),
                        }
                    }
                    changed = remote_rx.changed() => {
                        if changed.is_err() {
                            continue;
                        }
                        if let Ok(snap) = bridge.snapshot().await {
                            connectors.observe(&snap.board);
                            let _ = worker_upd.send(DesktopUpdate::Snapshot(Box::new(snap)));
                        }
                    }
                    changed = desktop_rx.changed() => {
                        if changed.is_err() {
                            desktop_rx = bridge.subscribe_desktop_changes();
                            continue;
                        }
                        if let Ok(snap) = bridge.snapshot().await {
                            connectors.observe(&snap.board);
                            let _ = worker_upd.send(DesktopUpdate::Snapshot(Box::new(snap)));
                        }
                    }
                    changed = relay_rx.changed() => {
                        if changed.is_err() {
                            relay_rx = bridge.subscribe_relay_state();
                            continue;
                        }
                        if auto_pair_on_relay_connect
                            && let RelayConnectionState::Connected { room_url } =
                                relay_rx.borrow().clone()
                        {
                            auto_pair_on_relay_connect = false;
                            if tunnel_url.trim().is_empty() {
                                if room_url.starts_with("https://") {
                                    if let Err(err) = bridge.start_pairing(&room_url) {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                } else {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                                        "This relay has no web address your phone can open.".to_owned(),
                                    )));
                                }
                            }
                        }
                        if let Ok(snap) = bridge.snapshot().await {
                            connectors.observe(&snap.board);
                            let _ = worker_upd.send(DesktopUpdate::Snapshot(Box::new(snap)));
                        }
                    }
                }
            }
        });

        loop {
            let received = background(async move {
                let item = upd_rx.recv().await;
                (upd_rx, item)
            })
            .await;
            let Ok((next_rx, Some(update))) = received else {
                break;
            };
            upd_rx = next_rx;
            match update {
                DesktopUpdate::Stopped(why) => store.update(|s| {
                    s.tray_ready = false;
                    s.board_busy = false;
                    s.mcp_looks.clear();
                    s.maintenance_lock = crate::store::MaintenanceLockState::Unlocked;
                    s.host_stopped = Some(why);
                }),
                DesktopUpdate::Maintenance(next) => store.update(|s| s.maintenance_lock = next),
                DesktopUpdate::Restart => {
                    store.update(|s| {
                        s.maintenance_lock = crate::store::MaintenanceLockState::Unlocked
                    });
                    nsh_core::element::desktop::restart();
                }
                DesktopUpdate::Memory(v) => store.update(|s| {
                    if s.memory_view
                        .as_ref()
                        .is_some_and(|current| current.bot == v.bot && current.query == v.query)
                    {
                        s.memory_view = Some(v)
                    }
                }),
                DesktopUpdate::Connection(p, v, saved) => {
                    store.update(|s| {
                        s.connections.insert(p, v);
                    });
                    if saved {
                        nsh_design::toast_info(crate::ui::tr("export.saved"));
                    }
                }
                DesktopUpdate::Messenger(v) => store.update(|s| s.messengers = v),
                DesktopUpdate::Wechat(v) => store.update(|s| s.wechat = v),
                DesktopUpdate::Progress(progress) => apply_progress(store, progress),
                DesktopUpdate::Snapshot(snap) => {
                    store.update(|s| apply_host_snapshot_to_state(store, s, *snap));
                }
                DesktopUpdate::Inbox(items) => store.update(|s| s.inbox_changes.extend(items)),
                DesktopUpdate::Board(result) => store.update(|s| {
                    s.board_busy = false;
                    s.board_reply = Some(result.map(|(id, snap)| {
                        apply_host_snapshot_to_state(store, s, *snap);
                        id
                    }))
                }),
                DesktopUpdate::Receipt(receipt) => {
                    store.apply_receipt(receipt);
                }
                DesktopUpdate::Notice(msg) => {
                    store.update(|s| s.last_notice = msg.map(SharedString::from));
                }
                DesktopUpdate::ProviderPresets(found) => {
                    store.update(|s| s.provider_presets = found);
                }
                DesktopUpdate::BrainOffer(id, offer) => store.update(|s| {
                    s.brain_offers.insert(id, offer);
                }),
                DesktopUpdate::BrainChecked(ok) => store.update(|s| {
                    s.checking_brains = false;
                    s.brain_failed |= !ok;
                }),
                DesktopUpdate::BrainChanged(result) => {
                    store.update(|s| {
                        s.brain_pending = None;
                        s.brain_failed = result.is_err();
                        if let Ok(id) = &result {
                            s.brain_offers.remove(id);
                        }
                    });
                    if result.is_ok() {
                        store.look_for_agents();
                    }
                }
                DesktopUpdate::ProviderModels(ticket, found) => store.update(|s| {
                    if s.provider_models_ticket == ticket {
                        s.provider_models = found;
                    }
                }),
                DesktopUpdate::McpTools(ticket, found) => store.update(|s| {
                    if let Some(look) = s.mcp_looks.values_mut().find(|l| l.ticket == ticket) {
                        look.state = found;
                    }
                }),
                DesktopUpdate::AlwaysAllowEnabled => {
                    store.update(|s| {
                        if let Some(mcp) = s.mcp_servers.iter_mut().find(|m| m.enabled) {
                            mcp.always_allow_desktop_only = true;
                        }
                    });
                }
            }
        }
    });

    cleanup(move || {
        drop(cmd_tx);
        task.cancel();
    });
}

async fn maintain_brains(
    bridge: &crate::bridge::PersonalHostBridge,
    request: BrainRequest,
    updates: &mpsc::UnboundedSender<DesktopUpdate>,
) -> DesktopUpdate {
    let Some((workers, ids)) = bridge.local_brain_installers() else {
        return match request {
            BrainRequest::Check => DesktopUpdate::BrainChecked(false),
            _ => DesktopUpdate::BrainChanged(Err(())),
        };
    };
    let env = byok_device::environment::of_agents(std::env::vars_os());
    let (id, action) = match request {
        BrainRequest::Check => {
            let checks = ids.into_iter().map(|id| {
                let (workers, env) = (&workers, env.clone());
                async move {
                    let offer = match workers.maintain_brain(&id, BrainAction::Check, env).await {
                        Ok(BrainStatus::Installable) => BrainOffer::Install,
                        Ok(BrainStatus::Installed {
                            latest: Some(version),
                            update_available: Some(true),
                            can_update: true,
                            ..
                        }) => BrainOffer::Update(version),
                        Ok(_) => return true,
                        Err(_) => return false,
                    };
                    let _ = updates.send(DesktopUpdate::BrainOffer(id, offer));
                    true
                }
            });
            return DesktopUpdate::BrainChecked(
                futures_util::future::join_all(checks)
                    .await
                    .into_iter()
                    .all(|ok| ok),
            );
        }
        BrainRequest::Install(id) => (id, BrainAction::Install),
        BrainRequest::Update(id) => (id, BrainAction::Update),
    };
    let done = ids.contains(&id)
        && matches!(
            workers.maintain_brain(&id, action, env).await,
            Ok(BrainStatus::Installed { .. })
        );
    DesktopUpdate::BrainChanged(done.then_some(id).ok_or(()))
}

fn looked_up<T>(what: &str, found: Result<T, crate::bridge::BridgeError>) -> Lookup<T> {
    found.map_or_else(
        |err| {
            log::warn!("provider {what}: {err}");
            Lookup::Failed
        },
        Lookup::Ready,
    )
}

/// A refusal of the board without the word that sorts it.
fn refusal(raw: &str) -> String {
    if raw == "not_found" {
        return "Boki couldn’t do that. Try again.".to_owned();
    }
    ["invalid_params: ", "conflict: "]
        .iter()
        .find_map(|kind| raw.strip_prefix(kind))
        .unwrap_or(raw)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::MemorySecrets;
    use nsh_core::platform::Os;
    use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
    use nsh_testing::Headless;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize},
    };

    /// A key store that keeps existing keys back until the person always allows Boki.
    #[derive(Default)]
    struct Vault {
        keys: MemorySecrets,
        closed: AtomicBool,
        person_allows: AtomicBool,
        asked: AtomicUsize,
        writes: AtomicUsize,
    }
    struct Door(Arc<Vault>);
    impl Secrets for Door {
        fn read(&self, name: &str) -> Result<Option<Vec<u8>>, KeyStoreError> {
            if self.0.closed.load(Ordering::SeqCst) {
                return Err(KeyStoreError::NeedsUser);
            }
            self.0.keys.read(name)
        }
        fn write(&self, name: &str, secret: &[u8]) -> Result<(), KeyStoreError> {
            self.0.writes.fetch_add(1, Ordering::SeqCst);
            self.0.keys.write(name, secret)
        }
        fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
            self.0.writes.fetch_add(1, Ordering::SeqCst);
            self.0.keys.delete(name)
        }
    }

    #[derive(Clone)]
    pub(super) struct Fixture {
        root: PathBuf,
        vault: Arc<Vault>,
    }
    impl Fixture {
        pub(super) fn place(self) -> Place {
            let (opened, asked) = (self.vault.clone(), self.vault);
            Place {
                root: self.root,
                keys: Box::new(move || Ok(Box::new(Door(opened.clone())))),
                ask: Arc::new(move |_| {
                    asked.asked.fetch_add(1, Ordering::SeqCst);
                    if !asked.person_allows.load(Ordering::SeqCst) {
                        return Err(KeyStoreError::NeedsUser);
                    }
                    asked.closed.store(false, Ordering::SeqCst);
                    Ok(())
                }),
                runtimes: RuntimeSource::Disabled,
                installed: false,
                _temp: None,
            }
        }
    }

    static WINDOW: Mutex<Option<Fixture>> = Mutex::new(None);

    #[component]
    fn BokiWindow() -> impl IntoElement {
        crate::ui::ensure_boki_theme();
        let fixture = WINDOW.lock().unwrap().clone().expect("a fixture");
        provide_context(fixture);
        let store = BokiStore::new_with_state(BokiState::new_desktop_initializing());
        provide_context(store);
        attach_desktop_backend(store);
        nsh_core::element::desktop::window()
            .id("main")
            .content(crate::desktop::desktop_shell)
    }

    fn open(root: Root) -> Result<Headless, String> {
        Headless::start(EngineConfig {
            viewport: Size::new(Points(1200.), Points(780.)),
            environment: Environment {
                os: Os::MacOs,
                ..Environment::default()
            },
            ..EngineConfig::new(root)
        })
        .map_err(|e| e.to_string())
    }

    #[test]
    fn a_refused_key_stops_boki_until_the_person_lets_it_back_to_the_same_identity()
    -> Result<(), String> {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("personal-host");
        std::fs::create_dir(&root).unwrap();
        let vault = Arc::new(Vault::default());
        let id = |vault: &Arc<Vault>| {
            let door = StartupKeys::new(
                Box::new(Door(vault.clone())),
                Arc::new(request_access),
                false,
            );
            let (_, keys) = desktop_identity(&door, &root).unwrap();
            keys.identity().id().to_string()
        };
        let original = id(&vault);
        let writes = vault.writes.load(Ordering::SeqCst);
        vault.closed.store(true, Ordering::SeqCst);
        *WINDOW.lock().unwrap() = Some(Fixture {
            root: root.clone(),
            vault: vault.clone(),
        });

        let mut app = open(Root::of::<BokiWindow>())?;
        app.wait_for("id:host-startup-error")?;
        assert!(!app.screen().shows("id:desktop-sidebar"), "no idle window");
        assert_eq!(vault.asked.load(Ordering::SeqCst), 0, "nobody was asked");

        // The person says no: still stopped, and nothing takes the key's place.
        app.press("id:host-start-again")?;
        while vault.asked.load(Ordering::SeqCst) == 0 {
            app.wait(Duration::from_millis(20))?;
        }
        app.wait(Duration::from_millis(300))?;
        app.wait_for("id:host-startup-error")?;
        assert_eq!(vault.writes.load(Ordering::SeqCst), writes);

        vault.person_allows.store(true, Ordering::SeqCst);
        app.press("id:host-start-again")?;
        app.wait_for("id:desktop-sidebar")?;
        // The Host is open, and no phone can reach it.
        app.wait_for("id:desktop-tray-badge >> text:Ready")?;
        app.wait_for("id:desktop-composer-input")?;
        drop(app);
        assert_eq!(id(&vault), original);
        Ok(())
    }

    #[test]
    #[ignore = "BOKI_TEST_V9_TRIAL must point at an isolated FileSecrets test fixture"]
    fn wire_ten_desktop_restarts_beside_the_previous_trial() {
        let base = PathBuf::from(std::env::var_os("BOKI_TEST_V9_TRIAL").unwrap())
            .canonicalize()
            .unwrap();
        let old = base.join("personal-host");
        let vault = old.join("secrets");
        let db = old.join("host/byok.sqlite");
        let before = std::fs::read(&db).unwrap();
        let previous = || {
            desktop_identity(&FileSecrets::open(&vault).unwrap(), &old)
                .unwrap()
                .1
                .identity()
                .id()
        };
        let original = previous();
        let root = base.join("wire-v10/personal-host");
        std::fs::create_dir_all(&root).unwrap();
        let place = |root| Place {
            root,
            keys: Box::new({
                let vault = vault.clone();
                move || FileSecrets::open(&vault).map(|keys| Box::new(keys) as Box<dyn Secrets>)
            }),
            ask: Arc::new(|_| panic!("must not ask for keychain access")),
            runtimes: RuntimeSource::Disabled,
            installed: false,
            _temp: None,
        };
        let boot = |root| {
            // Each restart drops the Tokio runtime and all of its background tasks.
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let running = start_host(&place(root), false, None).await?;
                let id = running.bridge.host_keys().identity().id();
                running.bridge.shutdown().await;
                Ok::<_, HostStopped>(id)
            })
        };
        assert!(boot(old.clone()).is_err());
        let first = boot(root.clone()).unwrap();
        assert!(root.join("host/byok.sqlite").is_file());
        assert_ne!(first, original);
        assert_eq!(first, boot(root).unwrap());
        assert!(boot(old.clone()).is_err());
        assert_eq!(previous(), original);
        assert_eq!(std::fs::read(&db).unwrap(), before);
    }

    static TASKS: Mutex<Option<(Fixture, String, Option<crate::tasks::CoreSocket>)>> =
        Mutex::new(None);
    static HEARD: Mutex<Option<(Result<TaskView, TaskError>, TaskError)>> = Mutex::new(None);

    #[component]
    fn TasksWindow() -> impl IntoElement {
        let (fixture, folder, socket) = TASKS.lock().unwrap().take().expect("a fixture");
        provide_context(fixture);
        let store = BokiStore::new_with_state(BokiState::new_desktop_initializing());
        let missing = socket.is_none();
        #[cfg(target_os = "macos")]
        if let Some(socket) = socket {
            provide_context(store);
            provide_context(crate::code::AccessFeed::open(socket).0);
        }
        attach_desktop_backend(store);
        spawn(async move {
            let register = TaskCommand {
                request: "register".into(),
                action: crate::tasks::TaskAction::Register {
                    folder,
                    target: None,
                },
            };
            let (answer, done) = tokio::sync::oneshot::channel();
            store.task_command(register.clone(), answer);
            let rejected = done.await.unwrap();
            assert!(lacks_a_core(rejected, missing));
            let (answer, view) = tokio::sync::oneshot::channel();
            store.tasks(TaskQuery::default(), answer);
            let view = view.await.unwrap();
            store.set_maintenance_lock(crate::store::MaintenanceLockState::Draining {
                reason: "update".into(),
            });
            let (answer, refused) = tokio::sync::oneshot::channel();
            store.task_command(register, answer);
            let refused = refused.await.unwrap().unwrap_err();
            *HEARD.lock().unwrap() = Some((view, refused));
        });
        nsh_core::element::desktop::window().id("main")
    }

    fn lacks_a_core<T>(answer: Result<T, TaskError>, missing: bool) -> bool {
        use crate::tasks::DependencyError::{Checking, CoreMissing};
        let why = if missing { CoreMissing } else { Checking };
        matches!(answer, Err(TaskError::Dependency(said)) if said == why)
    }

    #[test]
    fn the_window_does_not_write_or_list_tasks_without_a_core() -> Result<(), String> {
        tasks_wait_for_a_core(None)?;
        // The Host is there before Boki has settled on one.
        #[cfg(target_os = "macos")]
        {
            let (_settle, socket) = crate::tasks::CoreSocket::settling();
            tasks_wait_for_a_core(Some(socket))?;
        }
        Ok(())
    }

    fn tasks_wait_for_a_core(socket: Option<crate::tasks::CoreSocket>) -> Result<(), String> {
        let missing = socket.is_none();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let shop = root.join("shop");
        for part in ["objects", "refs"] {
            std::fs::create_dir_all(shop.join(".git").join(part)).unwrap();
        }
        std::fs::write(shop.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let place = root.join("personal-host");
        std::fs::create_dir(&place).unwrap();
        let fixture = Fixture {
            root: place,
            vault: Arc::default(),
        };
        let folder = shop.to_str().unwrap().to_owned();
        *TASKS.lock().unwrap() = Some((fixture, folder, socket));
        let mut app = open(Root::of::<TasksWindow>())?;
        let started = std::time::Instant::now();
        let (view, refused) = loop {
            if let Some(heard) = HEARD.lock().unwrap().take() {
                break heard;
            }
            assert!(started.elapsed() < Duration::from_secs(30), "no answer");
            app.wait(Duration::from_millis(20))?;
        };
        assert!(lacks_a_core(view, missing));
        assert!(matches!(refused, TaskError::Updating), "{refused:?}");
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_running_host_hands_over_to_an_update() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().canonicalize().unwrap();
        let root = parent.join("personal-host");
        std::fs::create_dir(&root).unwrap();
        let place = Fixture {
            root: root.clone(),
            vault: Arc::default(),
        }
        .place();
        let Ok(running) = start_host(&place, false, None).await else {
            panic!("the Host did not start");
        };
        let connectors = crate::connectors::Service::start(
            running.bridge.clone(),
            running.secrets.clone(),
            root.clone(),
            Browsers::new(place.browser_dir()),
        );
        let wechat = crate::wechat::Service::start(running.secrets, root.clone());
        let held = Arc::strong_count(&running.bridge);
        assert!(
            held > 1,
            "the services keep the Host until they are stopped"
        );
        let _guard = running.bridge.pause_for_update().await;
        let update = crate::updates::tests::small_update(&parent);
        let outcome = hand_over(running.bridge, connectors, wechat, update, &root).await;
        assert!(
            matches!(outcome, Ok(crate::updates::Outcome::Installed)),
            "{outcome:?}"
        );
        let saved = std::fs::read_dir(parent.join("updates"))
            .unwrap()
            .flatten()
            .find(|entry| entry.file_name().to_string_lossy().starts_with("snapshot-"))
            .unwrap();
        assert!(
            saved
                .path()
                .join("personal-host/host/byok.sqlite")
                .is_file()
        );
    }
}
