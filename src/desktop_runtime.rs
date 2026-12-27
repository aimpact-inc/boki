//! Live desktop runtime binding [`crate::bridge::PersonalHostBridge`] to [`crate::store::BokiStore`]
//! on a single FIFO background worker thread.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use boki_remote::{LanDirectConfig, RelayConnectionState, RouteKind};
use byok_kernel::TenantId;
use nsh_core::prelude::*;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use crate::bridge::{
    FileSecrets, HostAccountLoginSnapshot, HostUiSnapshot, PersonalHostBridge, PersonalHostConfig,
    SharedSecrets, desktop_identity,
};
use crate::store::{
    AccountLoginUiState, AccountRecord, ApprovalChoice, ApprovalTier, BokiState, BokiStore,
    HostReceipt, LiveStep, McpAllowlistEntry, McpServerRecord, MessageAuthor, MessageItem,
    MessageKey, NeedsYouReason, PairedPhone, PendingApproval, PendingRequestStatus, PluginRecord,
    ProviderRecord, ReceiptReply, RelayUiState, RequestKey, SkillRecord, StoreBackend, ThreadKind,
    ThreadStatus, ThreadSummary, TodoItem, TurnId,
};

struct TempRootGuard(PathBuf);

impl Drop for TempRootGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

enum DesktopCmd {
    Connection(crate::connectors::Provider, crate::connectors::Action),
    Wechat(crate::wechat::Command),
    Maintenance(crate::store::MaintenanceLockState),
    Suggestions(bool),
    CheckUpdate,
    Memory(String, String),
    Board(crate::board::BoardAction),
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
    SaveProvider {
        name: String,
        protocol: String,
        base_url: String,
        model: String,
        api_key: Zeroizing<String>,
    },
    RemoveProvider(String),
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
    },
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
    Wechat(crate::wechat::State),
    Progress(crate::bridge::HostProgress),
    Fatal(String),
    Maintenance(crate::store::MaintenanceLockState),
    Restart,
    Memory(crate::store::MemoryView),
    Board(Result<(String, Box<HostUiSnapshot>), String>),
    Snapshot(Box<HostUiSnapshot>),
    Receipt(HostReceipt),
    Notice(Option<String>),
    AlwaysAllowEnabled,
}

fn allocate_storage_root() -> (PathBuf, Option<TempRootGuard>, bool) {
    if let Some(dir) = data_dir() {
        let path = dir.join("personal-host");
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
                delivery_note: Some(crate::ui::locale::l("Awaiting receipt").into()),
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
                choices: vec![
                    ApprovalChoice {
                        id: "approve-once".into(),
                        label: crate::ui::locale::l("Approve once").into(),
                        approve: true,
                        desktop_only: false,
                    },
                    ApprovalChoice {
                        id: "reject".into(),
                        label: crate::ui::locale::l("Reject").into(),
                        approve: false,
                        desktop_only: false,
                    },
                    ApprovalChoice {
                        id: "always-allow".into(),
                        label: crate::ui::locale::l("Always allow (Desktop)").into(),
                        approve: true,
                        desktop_only: true,
                    },
                ],
                allow_always_on_desktop: true,
            },
        );
    }

    let prev_active = state.active_thread_id.clone();
    let next_active = if !prev_active.is_empty() && threads.iter().any(|t| t.id == prev_active) {
        prev_active
    } else {
        threads.first().map(|t| t.id.clone()).unwrap_or_default()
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
            is_default: a.is_default,
            host_state: SharedString::from(a.host_state),
            supports_login: a.supports_login,
            supports_quota_probe: a.supports_quota_probe,
            quota_summary: a.quota_summary.map(SharedString::from),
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
            let hint = format!("{} · {} · {}", p.protocol, p.base_url, p.model);
            let enabled = !matches!(p.key_state, crate::store::ProviderKeyState::Missing);
            ProviderRecord {
                id: SharedString::from(p.name.clone()),
                name: SharedString::from(p.name),
                protocol: SharedString::from(p.protocol),
                base_url: SharedString::from(p.base_url),
                model: SharedString::from(p.model),
                key_state: p.key_state,
                enabled,
                model_hint: SharedString::from(hint),
            }
        })
        .collect();
    state.skills = snap
        .skills
        .into_iter()
        .map(|s| {
            let scope = crate::ui::locale::local_format!(
                "{} files · {}",
                "{} 个文件 · {}",
                "{} 個檔案 · {}",
                s.files,
                s.digest
            );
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
                crate::ui::locale::l("secret stored")
            } else {
                crate::ui::locale::l("no secret")
            };
            let transport_note =
                SharedString::from(format!("{} · {secret_note}", srv.auth_summary));
            McpServerRecord {
                id: SharedString::from(srv.id),
                name: SharedString::from(srv.name),
                url,
                auth_summary: SharedString::from(srv.auth_summary),
                has_secret: srv.has_secret,
                enabled: true,
                always_allow_desktop_only: allowed,
                transport_note,
            }
        })
        .collect();
    state.mcp_allowlist = mcp_allowlist;
}

struct DesktopHostBackend {
    store: BokiStore,
    tx: mpsc::UnboundedSender<DesktopCmd>,
}

impl StoreBackend for DesktopHostBackend {
    fn maintenance(&self, next: crate::store::MaintenanceLockState) {
        let _ = self.tx.send(DesktopCmd::Maintenance(next));
    }
    fn connection(&self, p: crate::connectors::Provider, op: crate::connectors::Action) {
        if self.tx.send(DesktopCmd::Connection(p, op)).is_err() {
            self.store
                .set_notice(Some(crate::ui::locale::l("Host unavailable").into()))
        }
    }
    fn wechat(&self, cmd: crate::wechat::Command) {
        if self.tx.send(DesktopCmd::Wechat(cmd)).is_err() {
            self.store.set_notice(Some(
                crate::ui::locale::l("Desktop host unavailable.").into(),
            ))
        }
    }
    fn set_suggestions(&self, enabled: bool) {
        let _ = self.tx.send(DesktopCmd::Suggestions(enabled));
    }
    fn check_update(&self) {
        let _ = self.tx.send(DesktopCmd::CheckUpdate);
    }
    fn read_memory(&self, bot: String, query: String) {
        let _ = self.tx.send(DesktopCmd::Memory(bot, query));
    }
    fn board_action(&self, a: crate::board::BoardAction) {
        if self.tx.send(DesktopCmd::Board(a)).is_err() {
            self.store.update(|s| {
                s.board_busy = false;
                s.board_reply = Some(Err(crate::ui::locale::l("Host unavailable").to_owned()))
            });
        }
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
            return Err(crate::ui::locale::l("Host unavailable").into());
        }
        let mut out = Err(SharedString::from(crate::ui::locale::l("not run")));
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
                    reason: crate::ui::locale::l("Host unavailable").into(),
                },
            });
            return Err(crate::ui::locale::l("Host unavailable").into());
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
                return Err(SharedString::from(crate::ui::locale::l(
                    "maintenance lock active",
                )));
            }
            let Some(approval) = s.pending_approvals.get(thread_id) else {
                return Err(SharedString::from(crate::ui::locale::l(
                    "no pending approval",
                )));
            };
            if approval.approval_id.as_ref() != approval_id {
                return Err(SharedString::from(crate::ui::locale::l(
                    "stale approval id",
                )));
            }
            let Some(choice) = approval.choices.iter().find(|c| c.id.as_ref() == choice_id) else {
                return Err(SharedString::from(crate::ui::locale::l(
                    "unknown approval choice",
                )));
            };
            if from_mobile && choice.desktop_only {
                return Err(SharedString::from(crate::ui::locale::l(
                    "AlwaysAllow is desktop-only",
                )));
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
            .map_err(|_| SharedString::from(crate::ui::locale::l("Desktop host stopped")))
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

    fn save_provider(
        &self,
        name: &str,
        protocol: &str,
        base_url: &str,
        model: &str,
        api_key: &str,
    ) {
        let _ = self.tx.send(DesktopCmd::SaveProvider {
            name: name.to_owned(),
            protocol: protocol.to_owned(),
            base_url: base_url.to_owned(),
            model: model.to_owned(),
            api_key: Zeroizing::new(api_key.to_owned()),
        });
    }

    fn remove_provider(&self, name: &str) {
        let _ = self.tx.send(DesktopCmd::RemoveProvider(name.to_owned()));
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

    fn add_remote_mcp(&self, name: &str, url: &str, bearer_token: Option<&str>) {
        let _ = self.tx.send(DesktopCmd::AddRemoteMcp {
            name: name.to_owned(),
            url: url.to_owned(),
            bearer_token: bearer_token
                .filter(|t| !t.trim().is_empty())
                .map(|t| Zeroizing::new(t.to_owned())),
        });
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
    #[cfg(target_os = "macos")]
    attach_backend(store, crate::keychain::Recovery::install(), false);
    #[cfg(not(target_os = "macos"))]
    attach_backend(store);
}
pub(crate) fn attach_backend(
    store: BokiStore,
    #[cfg(target_os = "macos")] recovery: crate::keychain::Recovery,
    #[cfg(target_os = "macos")] interactive: bool,
) {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<DesktopCmd>();
    let (upd_tx, mut upd_rx) = mpsc::unbounded_channel::<DesktopUpdate>();
    store.attach_backend(Rc::new(DesktopHostBackend {
        store,
        tx: cmd_tx.clone(),
    }));

    let task = spawn(async move {
        let (root, temp_guard, is_production) = allocate_storage_root();
        let worker_upd = upd_tx;
        #[cfg(target_os = "macos")]
        let denied = Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(target_os = "macos")]
        let worker_denied = denied.clone();
        let _worker = background(async move {
            let _temp_guard = temp_guard;
            let data = root
                .parent()
                .expect("personal host directory")
                .to_path_buf();
            if is_production && let Err(e) = crate::updates::recover(&data) {
                let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                    crate::ui::locale::local_format!(
                        "Update recovery: {e}",
                        "更新恢复 · {e}",
                        "更新恢復 · {e}"
                    ),
                )));
                return;
            }
            #[cfg(target_os = "macos")]
            let mut startup = None;
            let shared_secrets = if is_production {
                match byok_platform::key_store::KeyStore::open() {
                    #[cfg(not(target_os = "macos"))]
                    Ok(ks) => SharedSecrets::new(Arc::new(ks)),
                    #[cfg(target_os = "macos")]
                    Ok(ks) => {
                        let keys =
                            crate::keychain::StartupKeys::new(ks, interactive, worker_denied);
                        startup = Some(keys.clone());
                        keys.shared()
                    }
                    Err(err) => {
                        log::error!("Failed to open OS KeyStore: {err}");
                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                            crate::ui::locale::local_format!(
                                "OS KeyStore unavailable (refusing insecure fallback): {err}",
                                "系统密钥库不可用，已停止启动。{err}",
                                "系統金鑰庫不可用，已停止啓動。{err}"
                            ),
                        )));
                        return;
                    }
                }
            } else {
                match FileSecrets::open(&root.join("secrets")) {
                    Ok(fs) => SharedSecrets::new(Arc::new(fs)),
                    Err(err) => {
                        log::error!("Failed to open test FileSecrets: {err}");
                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                            crate::ui::locale::local_format!(
                                "Failed to open isolated secret store: {err}",
                                "无法打开隔离密钥库 · {err}",
                                "無法打開隔離金鑰庫 · {err}"
                            ),
                        )));
                        return;
                    }
                }
            };
            let (sign_key, host_keys) = match desktop_identity(&shared_secrets, &root) {
                Ok(pair) => pair,
                Err(err) => {
                    log::error!("Failed to load or generate host keys: {err}");
                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                        crate::ui::locale::local_format!(
                            "Failed to load host keys: {err}",
                            "无法读取主机密钥 · {err}",
                            "無法讀取主機金鑰 · {err}"
                        ),
                    )));
                    return;
                }
            };
            let tenant = match TenantId::new("tenant-boki") {
                Ok(t) => t,
                Err(err) => {
                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                    return;
                }
            };
            let _ = std::fs::create_dir_all(&root);
            let mut config = PersonalHostConfig::new(root.clone(), "boki-desktop", tenant);
            match crate::bridge::discover_worker_descriptors(&config.runtime_source, &root).await {
                Ok(descriptors) if !descriptors.is_empty() => {
                    config = config.with_account_descriptors(descriptors);
                }
                Ok(_) => {}
                Err(err) => {
                    log::warn!("Skipping initial account descriptor discovery: {err}");
                }
            }
            let bridge = match PersonalHostBridge::open(
                config,
                host_keys,
                sign_key,
                Box::new(shared_secrets.clone()),
            ) {
                Ok(b) => Arc::new(b),
                Err(err) => {
                    log::error!("Failed to open Personal Host: {err}");
                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                        crate::ui::locale::local_format!(
                            "Failed to open Personal Host: {err}",
                            "无法打开本机服务 · {err}",
                            "無法打開本機服務 · {err}"
                        ),
                    )));
                    return;
                }
            };
            if let Err(err) = bridge.bootstrap_host().await {
                log::error!("Failed to bootstrap Personal Host: {err}");
                let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                    crate::ui::locale::local_format!(
                        "Failed to bootstrap Personal Host: {err}",
                        "无法初始化本机服务 · {err}",
                        "無法初始化本機服務 · {err}"
                    ),
                )));
                return;
            }
            let mut connectors = crate::connectors::Service::start(
                bridge.clone(),
                shared_secrets.clone(),
                root.clone(),
            );
            match bridge.snapshot().await {
                Ok(snap) => {
                    connectors.observe(&snap.board);
                    let _ = worker_upd.send(DesktopUpdate::Snapshot(Box::new(snap)));
                }
                Err(err) => {
                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                        crate::ui::locale::local_format!(
                            "Cannot read the local workspace: {err}",
                            "无法读取本地工作区 · {err}",
                            "無法讀取本機工作區 · {err}"
                        ),
                    )));
                    bridge.shutdown().await;
                    return;
                }
            }

            #[cfg(target_os = "macos")]
            if let Some(keys) = startup {
                keys.finish();
            }
            let mut wechat = crate::wechat::Service::start(shared_secrets, root.clone());
            let mut wechat_open = true;
            let mut prepared = None::<crate::updates::Prepared>;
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
                            bridge.shutdown().await;
                            break;
                        };
                        use crate::store::MaintenanceLockState as Lock;
                        if maintenance.is_some() && !matches!(cmd,DesktopCmd::Shutdown(_)|DesktopCmd::Maintenance(_)|DesktopCmd::Suggestions(_)){
                            let notice=crate::ui::locale::l("Finish maintenance before changing this workspace.");
                            let response=match cmd{
                                DesktopCmd::Board(_)=>DesktopUpdate::Board(Err(notice.to_owned())),
                                DesktopCmd::SendMessage{request_key,..}=>DesktopUpdate::Receipt(HostReceipt{request_key,reply:ReceiptReply::Rejected{reason:notice.into()}}),
                                DesktopCmd::Memory(bot,query)=>DesktopUpdate::Memory(crate::store::MemoryView{bot,query,result:Some(Err(notice.into()))}),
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
                            DesktopCmd::Wechat(cmd)=>{
                                if wechat.tx.try_send(cmd).is_err(){
                                    let _=worker_upd.send(DesktopUpdate::Notice(Some(crate::ui::locale::l("WeChat is busy. Try again.").into())));
                                }
                            }
                            DesktopCmd::Suggestions(enabled)=>{
                                if let Err(e)=bridge.set_suggestions(enabled).await{
                                    let _=worker_upd.send(DesktopUpdate::Notice(Some(e.to_string())));
                                }
                            }
                            DesktopCmd::CheckUpdate=>{
                                let guard=bridge.pause_for_update().await;
                                match crate::updates::check(&data).await{
                                    Ok(Some(stage))=>{
                                        let version=stage.version().to_string().into();
                                        prepared=Some(stage);
                                        maintenance=Some(guard);
                                        let _=worker_upd.send(DesktopUpdate::Maintenance(Lock::ReadyForHandover{version}));
                                    }
                                    result=>{
                                        let message=result.err().map_or_else(||crate::ui::locale::l("This version is up to date.").to_owned(),|e|e.to_string());
                                        let _=worker_upd.send(DesktopUpdate::Notice(Some(message)));
                                        let _=worker_upd.send(DesktopUpdate::Maintenance(Lock::Unlocked));
                                    }
                                }
                            }
                            DesktopCmd::Maintenance(Lock::Installing)=>{
                                let Some(stage)=prepared.take() else{
                                    let _=worker_upd.send(DesktopUpdate::Maintenance(Lock::Failed{message:crate::ui::locale::l("No verified update is staged.").into()}));
                                    maintenance=None;
                                    continue;
                                };
                                let idle=bridge.snapshot().await.is_ok_and(|s|s.pending_approvals.is_empty() && s.threads.iter().all(|t|t.active_turn_id.is_none()));
                                if !idle || Arc::strong_count(&bridge)!=1{
                                    maintenance=None;
                                    let _=worker_upd.send(DesktopUpdate::Maintenance(Lock::Failed{message:crate::ui::locale::l("Finish pending work before installing.").into()}));
                                    continue
                                }
                                nsh_core::restart::remember_program();
                                let stopped=tokio::time::timeout(std::time::Duration::from_secs(10),bridge.shutdown()).await;
                                drop(bridge);
                                let outcome=if stopped.is_ok(){stage.finish(&root)}else{Err(std::io::Error::other(crate::ui::locale::l("Host did not stop in time")))};
                                match outcome{
                                    Ok(crate::updates::Outcome::Installed)=>{let _=worker_upd.send(DesktopUpdate::Restart);}
                                    Ok(crate::updates::Outcome::Restored(reason))=>{
                                        log::warn!("Upgrade rolled back: {reason}");
                                        let _=worker_upd.send(DesktopUpdate::Restart);
                                    }
                                    Err(e)=>{let _=worker_upd.send(DesktopUpdate::Fatal(crate::ui::locale::local_format!("Update stopped. The Host is offline. {e}","更新已停止，本机服务离线。{e}","更新已停止，本機服務離線。{e}")));}
                                }
                                break;
                            }
                            DesktopCmd::Maintenance(state)=>{
                                if state.blocks_mutations(){
                                    if maintenance.is_none(){maintenance=Some(bridge.pause_for_update().await);}
                                }else{prepared=None;maintenance=None;}
                            }
                            DesktopCmd::Shutdown(done) => {
                                bridge.shutdown().await;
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
                                        crate::ui::locale::l("Enter a Relay URL (https://...) first.").to_owned(),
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
                                                        crate::ui::locale::l("Loopback HTTP relay connected; enter an HTTPS room URL above to mint a pairing QR.").to_owned(),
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
                                        crate::ui::locale::l("Enable the loopback listener or connect a Relay first.")
                                            .to_owned(),
                                    )));
                                } else {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                                        crate::ui::locale::l("Enter an HTTPS tunnel URL to mint a pairing QR.").to_owned(),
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
                            DesktopCmd::SaveProvider {
                                name,
                                protocol,
                                base_url,
                                model,
                                api_key,
                            } => match bridge.save_provider(
                                &name,
                                &protocol,
                                &base_url,
                                &model,
                                &api_key,
                            ) {
                                Ok(()) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                }
                                Err(err) => {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            },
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
                                            Some(crate::ui::locale::local_format!("Plugin installed with diagnostics: {}","插件已安装，诊断信息为 {}","外掛已安裝，診斷資訊為 {}",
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
                            } => {
                                let token_ref = bearer_token.as_deref().map(String::as_str);
                                match bridge.add_remote_mcp(&name, &url, token_ref) {
                                    Ok(()) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(None));
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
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
                            DesktopCmd::Board(action)=>{
                                let result=match bridge.board_action(action).await {
                                    Ok(id)=>bridge.snapshot().await.map(|s|(id,Box::new(s))).map_err(|e|crate::ui::locale::local_format!("Saved, but the workspace could not refresh: {e}","已保存，但无法刷新工作区。{e}","已儲存，但無法重新整理工作區。{e}")),
                                    Err(e)=>Err(e.to_string()),
                                };
                                let _=worker_upd.send(DesktopUpdate::Board(result));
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
                                            bridge.set_unattended_consent(true);
                                            let _ = worker_upd.send(DesktopUpdate::AlwaysAllowEnabled);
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
                    Some((provider,state,saved))=connectors.rx.recv()=>{
                        let _=worker_upd.send(DesktopUpdate::Connection(provider,state,saved));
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
                                        crate::ui::locale::l("Loopback HTTP relay connected; enter an HTTPS room URL above to mint a pairing QR.").to_owned(),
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
                #[cfg(target_os = "macos")]
                if denied.load(Ordering::Acquire) && !store.read_untracked(|s| s.tray_ready) {
                    recovery.available.set(true);
                }
                break;
            };
            upd_rx = next_rx;
            match update {
                DesktopUpdate::Fatal(message) => store.update(|s| {
                    s.tray_ready = false;
                    s.board_busy = false;
                    s.last_notice = Some(message.clone().into());
                    s.maintenance_lock = crate::store::MaintenanceLockState::Failed {
                        message: message.into(),
                    };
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
                        nsh_design::toast_info(crate::ui::locale::l("Document saved"));
                    }
                }
                DesktopUpdate::Wechat(v) => store.update(|s| s.wechat = v),
                DesktopUpdate::Progress(progress) => apply_progress(store, progress),
                DesktopUpdate::Snapshot(snap) => {
                    store.update(|s| apply_host_snapshot_to_state(store, s, *snap));
                }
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
