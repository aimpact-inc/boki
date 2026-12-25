//! Live desktop runtime binding [`crate::bridge::PersonalHostBridge`] to [`crate::store::BokiStore`]
//! on a single FIFO background worker thread.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use boki_remote::{HostKeys, LanDirectConfig, P256PrivateKey, RelayConnectionState, RouteKind};
use byok_kernel::TenantId;
use nsh_core::prelude::*;
use tokio::sync::mpsc;

use crate::bridge::{HostUiSnapshot, MemorySecrets, PersonalHostBridge, PersonalHostConfig};
use crate::store::{
    ApprovalChoice, ApprovalTier, BokiState, BokiStore, HostReceipt, LiveStep, MessageAuthor,
    MessageItem, MessageKey, NeedsYouReason, PairedPhone, PendingApproval, PendingRequestStatus,
    ReceiptReply, RelayUiState, RequestKey, StoreBackend, ThreadKind, ThreadStatus, ThreadSummary,
    TodoItem, TurnId,
};

struct TempRootGuard(PathBuf);

impl Drop for TempRootGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

enum DesktopCmd {
    SetRemoteEnabled(bool),
    SetTunnelUrl(String),
    SetRelayUrl(String),
    SetRelayEnabled(bool),
    ResumeRelay,
    SetLanDirectEnabled(bool),
    SetManualTailnetAddr(String),
    MintPairingQr,
    RevokePhone(String),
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
}

enum DesktopUpdate {
    Snapshot(Box<HostUiSnapshot>),
    Receipt(HostReceipt),
    Notice(Option<String>),
    AlwaysAllowEnabled,
}

fn generate_host_keys() -> Result<(P256PrivateKey, Arc<HostKeys>), String> {
    let mut sign_bytes = [0u8; 32];
    let mut kem_bytes = [0u8; 32];
    getrandom::fill(&mut sign_bytes).map_err(|e| e.to_string())?;
    getrandom::fill(&mut kem_bytes).map_err(|e| e.to_string())?;
    let sign = P256PrivateKey::from_bytes(&sign_bytes).map_err(|e| e.to_string())?;
    let kem = P256PrivateKey::from_bytes(&kem_bytes).map_err(|e| e.to_string())?;
    let keys = HostKeys::new(sign.clone(), kem)
        .map(Arc::new)
        .map_err(|e| e.to_string())?;
    Ok((sign, keys))
}

fn allocate_storage_root() -> (PathBuf, Option<TempRootGuard>) {
    if let Some(dir) = data_dir() {
        let path = dir.join("personal-host");
        let _ = std::fs::create_dir_all(&path);
        let canonical = path.canonicalize().unwrap_or(path);
        return (canonical, None);
    }
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("boki-desktop-{}-{seq}", std::process::id()));
    let _ = std::fs::create_dir_all(&path);
    let canonical = path.canonicalize().unwrap_or(path);
    (canonical.clone(), Some(TempRootGuard(canonical)))
}

fn apply_host_snapshot_to_state(state: &mut BokiState, snap: HostUiSnapshot) {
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
    }

    let live_steps = snap
        .live_steps
        .into_iter()
        .map(|s| LiveStep {
            seq: s.seq,
            turn_id: TurnId::new(s.turn_id),
            summary: SharedString::from(s.summary),
            detail: s.detail.map(SharedString::from),
        })
        .collect();

    let todos_by_turn = snap
        .todos_by_turn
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

    let prev_active = state.active_thread_id.clone();
    let next_active = if !prev_active.is_empty() && threads.iter().any(|t| t.id == prev_active) {
        prev_active
    } else {
        threads.first().map(|t| t.id.clone()).unwrap_or_default()
    };

    state.threads = threads;
    state.active_thread_id = next_active;
    state.messages = messages;
    state.pending_approvals = pending_approvals;
    state.live_steps = live_steps;
    state.todos_by_turn = todos_by_turn;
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
}

struct DesktopHostBackend {
    store: BokiStore,
    tx: mpsc::UnboundedSender<DesktopCmd>,
}

impl StoreBackend for DesktopHostBackend {
    fn send_owner_message(
        &self,
        thread_id: &str,
        body: &str,
        now_ms: u64,
        from_mobile: bool,
    ) -> Result<(RequestKey, MessageKey), SharedString> {
        let mut out = Err(SharedString::from("not run"));
        self.store.update(|s| {
            out = s
                .send_owner_message(thread_id, body, now_ms, from_mobile)
                .map_err(SharedString::from);
        });
        let (request_key, message_key) = out?;
        let _ = self.tx.send(DesktopCmd::SendMessage {
            thread_id: thread_id.to_owned(),
            request_key: request_key.clone(),
            message_key: message_key.clone(),
            text: body.trim().to_owned(),
            now_ms,
        });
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
                return Err(SharedString::from("maintenance lock active"));
            }
            let Some(approval) = s.pending_approvals.get(thread_id) else {
                return Err(SharedString::from("no pending approval"));
            };
            if approval.approval_id.as_ref() != approval_id {
                return Err(SharedString::from("stale approval id"));
            }
            let Some(choice) = approval.choices.iter().find(|c| c.id.as_ref() == choice_id) else {
                return Err(SharedString::from("unknown approval choice"));
            };
            if from_mobile && choice.desktop_only {
                return Err(SharedString::from("AlwaysAllow is desktop-only"));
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
            .map_err(|_| SharedString::from("Desktop host stopped"))
    }

    fn revoke_phone(&self, phone_id: &str) {
        let _ = self.tx.send(DesktopCmd::RevokePhone(phone_id.to_owned()));
    }
}

/// Attaches a real SQLite-backed [`PersonalHostBridge`] onto `store` with zero TCP ports open
/// until the user explicitly toggles Mobile Remote on.
pub fn attach_desktop_backend(store: BokiStore) {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<DesktopCmd>();
    let (upd_tx, mut upd_rx) = mpsc::unbounded_channel::<DesktopUpdate>();
    store.attach_backend(Rc::new(DesktopHostBackend {
        store,
        tx: cmd_tx.clone(),
    }));

    let task = spawn(async move {
        let (root, temp_guard) = allocate_storage_root();
        let worker_upd = upd_tx.clone();
        let _worker = background(async move {
            let _temp_guard = temp_guard;
            let (sign_key, host_keys) = match generate_host_keys() {
                Ok(pair) => pair,
                Err(err) => {
                    log::error!("Failed to generate host keys: {err}");
                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(format!(
                        "Failed to generate host keys: {err}"
                    ))));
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
            let config = PersonalHostConfig::new(root, "boki-desktop", tenant);
            let bridge = match PersonalHostBridge::open(
                config,
                host_keys,
                sign_key,
                Box::new(MemorySecrets::default()),
            ) {
                Ok(b) => b,
                Err(err) => {
                    log::error!("Failed to open Personal Host: {err}");
                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(format!(
                        "Failed to open Personal Host: {err}"
                    ))));
                    return;
                }
            };
            if let Err(err) = bridge.bootstrap_default_workspace().await {
                log::error!("Failed to bootstrap workspace: {err}");
                let _ = worker_upd.send(DesktopUpdate::Notice(Some(format!(
                    "Failed to bootstrap workspace: {err}"
                ))));
                return;
            }
            if let Ok(snap) = bridge.snapshot().await {
                let _ = worker_upd.send(DesktopUpdate::Snapshot(Box::new(snap)));
            }

            let mut ws_rx = bridge.remote_handler().subscribe_changes();
            let mut remote_rx = bridge.remote_service().subscribe_changes();
            let mut relay_rx = bridge.subscribe_relay_state();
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
                            bridge.disable_remote().await;
                            break;
                        };
                        match cmd {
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
                                        "Enter a Relay URL (https://...) first.".to_owned(),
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
                                                        "Loopback HTTP relay connected; enter an HTTPS room URL above to mint a pairing QR.".to_owned(),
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
                                        "Enable the loopback listener or connect a Relay first."
                                            .to_owned(),
                                    )));
                                } else {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(
                                        "Enter an HTTPS tunnel URL to mint a pairing QR.".to_owned(),
                                    )));
                                }
                            }
                            DesktopCmd::RevokePhone(phone_id) => {
                                if let Err(err) = bridge.revoke_phone(&phone_id).await {
                                    let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                }
                            }
                            DesktopCmd::SendMessage {
                                thread_id,
                                request_key,
                                message_key,
                                text,
                                now_ms,
                            } => {
                                let reply = match bridge.submit_owner_message(
                                    &thread_id,
                                    request_key.as_str(),
                                    Some(message_key.as_str()),
                                    &text,
                                    now_ms,
                                ) {
                                    Ok(turn_id) => ReceiptReply::Turn(TurnId::new(turn_id)),
                                    Err(reason) => ReceiptReply::Rejected {
                                        reason: SharedString::from(reason),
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
                                            let _ = worker_upd.send(DesktopUpdate::AlwaysAllowEnabled);
                                        }
                                    }
                                    Err(err) => {
                                        let _ = worker_upd.send(DesktopUpdate::Notice(Some(err.to_string())));
                                    }
                                }
                            }
                        }
                        if let Ok(snap) = bridge.snapshot().await {
                            let _ = worker_upd.send(DesktopUpdate::Snapshot(Box::new(snap)));
                        }
                    }
                    changed = ws_rx.changed() => {
                        if changed.is_err() {
                            continue;
                        }
                        if let Ok(snap) = bridge.snapshot().await {
                            let _ = worker_upd.send(DesktopUpdate::Snapshot(Box::new(snap)));
                        }
                    }
                    changed = remote_rx.changed() => {
                        if changed.is_err() {
                            continue;
                        }
                        if let Ok(snap) = bridge.snapshot().await {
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
                                        "Loopback HTTP relay connected; enter an HTTPS room URL above to mint a pairing QR.".to_owned(),
                                    )));
                                }
                            }
                        }
                        if let Ok(snap) = bridge.snapshot().await {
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
                DesktopUpdate::Snapshot(snap) => {
                    store.update(|s| apply_host_snapshot_to_state(s, *snap));
                }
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
