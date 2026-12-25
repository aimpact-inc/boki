//! Live mobile remote backend wiring `boki_remote` (`QrPayload`, `resolve_pairing_endpoint`,
//! `pair_with_host`, `connect_managed` / `PhoneConnection`, `StoredPhonePairing`) to `BokiStore`.
//!
//! All async transport work runs under a single root-owned task channel attached in
//! [`attach_mobile_backend`] so branch transitions (`Pairing -> Chat -> Threads`) never cancel
//! in-flight handshakes, reconciliations, message sends, or approval commits.
//!
//! Compiles on ALL targets including iOS and Android (zero desktop `byok-platform` dependencies).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use boki_remote::{
    ActiveTransportRoute, ClientError, PairedHost, PhoneConnection, PhoneInbound, PhoneKeys,
    QrPayload, RemoteEndpoint, StoredPhonePairing, connect_managed, generate_phone_keypair,
    now_unix_ms, pair_with_host, resolve_paired_endpoint, resolve_pairing_endpoint,
};
use nsh_core::platform::Lifecycle;
use nsh_core::prelude::*;
use nsh_core::storage::Storage;
use nsh_core::time::unix_ms;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::store::{
    ApprovalChoice, ApprovalTier, BokiState, BokiStore, HostReceipt, MessageAuthor, MessageItem,
    MessageKey, MobileConnectionState, MobileScreen, NeedsYouReason, PendingApproval,
    PendingRequestStatus, ReceiptReply, RequestKey, StoreBackend, ThreadKind, ThreadStatus,
    ThreadSummary, TurnId,
};

/// Single key holding the encrypted-pairing identity record in NSH `Storage`.
pub const MOBILE_PAIRING_STORAGE_KEY: &str = "boki.mobile.pairing.v1";

type SavedPairing = (Arc<PhoneKeys>, PairedHost, Option<String>);

/// Builds initial mobile state strictly from `Storage` without writing signals during render.
pub fn initial_mobile_state() -> BokiState {
    let mut state = BokiState::new_mobile_unpaired();
    if let Some(raw) = Storage::get_item(MOBILE_PAIRING_STORAGE_KEY) {
        if StoredPhonePairing::from_json(&raw).is_ok() {
            state.has_saved_mobile_pairing = true;
            state.mobile_connection = MobileConnectionState::Reconciling;
            state.mobile_screen = MobileScreen::Chat;
        } else {
            Storage::remove_item(MOBILE_PAIRING_STORAGE_KEY);
            state.last_notice = Some("Saved pairing data was invalid and cleared.".into());
        }
    }
    state
}

/// Projects sanitized `status`, `board.view`, and `activity.cards` replies into `BokiState`.
///
/// Always strips desktop-only actions (`AlwaysAllow`) and preserves any local unsettled
/// `PendingRequest` owner bubbles keyed by [`MessageKey`].
pub fn apply_remote_snapshot_to_state(
    state: &mut BokiState,
    _status: &Value,
    board: &Value,
    cards: &Value,
) {
    let mut approval_cards: HashMap<String, (String, String, String)> = HashMap::new();
    if let Some(arr) = cards.as_array() {
        for card in arr {
            let Some(task_id) = card.get("taskId").and_then(Value::as_str) else {
                continue;
            };
            let turn_id = card
                .get("turnId")
                .and_then(Value::as_str)
                .unwrap_or("turn-active")
                .to_owned();
            let active_tool = card
                .get("summary")
                .and_then(|s| s.get("activeTool"))
                .and_then(Value::as_str)
                .unwrap_or("ToolGate")
                .to_owned();
            if let Some(items) = card
                .get("approvals")
                .and_then(|a| a.get("items"))
                .and_then(Value::as_array)
            {
                for item in items {
                    if item.get("status").and_then(Value::as_str) == Some("pending")
                        && let Some(aid) = item.get("approvalId").and_then(Value::as_str)
                    {
                        let summary = item
                            .get("summary")
                            .and_then(Value::as_str)
                            .unwrap_or(&active_tool)
                            .to_owned();
                        approval_cards.insert(
                            aid.to_owned(),
                            (task_id.to_owned(), turn_id.clone(), summary),
                        );
                    }
                }
            }
        }
    }

    let mut threads = Vec::new();
    let mut pending_approvals = HashMap::new();

    if let Some(groups) = board.get("groups").and_then(Value::as_array) {
        for group in groups {
            let group_status = group
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("idle");
            let Some(items) = group.get("threads").and_then(Value::as_array) else {
                continue;
            };
            for t in items {
                let Some(id) = t.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let origin = t.get("origin").and_then(Value::as_str).unwrap_or("owner");
                let title = t.get("title").and_then(Value::as_str).unwrap_or(id);
                let subtitle = t.get("note").and_then(Value::as_str).unwrap_or("");
                let status_str = t
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or(group_status);
                let review_seq = t.get("reviewSeq").and_then(Value::as_u64).unwrap_or(0);
                let unread = t.get("unread").and_then(Value::as_bool).unwrap_or(false);

                let thread_approvals = t.get("approvals").and_then(Value::as_array);
                let first_approval = thread_approvals.and_then(|arr| arr.first());
                let needs_you_reason = first_approval.map(|_| NeedsYouReason::ToolApproval);

                let status = match status_str {
                    "needs_you" => ThreadStatus::NeedsYou,
                    "working" => ThreadStatus::Working,
                    "ready_for_review" => ThreadStatus::ReadyForReview,
                    "waiting" => ThreadStatus::Waiting,
                    "resolved" => ThreadStatus::Resolved,
                    _ => ThreadStatus::Idle,
                };

                let active_turn_id = first_approval
                    .and_then(|a| a.get("approvalId").and_then(Value::as_str))
                    .and_then(|aid| approval_cards.get(aid))
                    .map(|(_, turn_id, _)| TurnId::new(turn_id.clone()));

                if let Some(a) = first_approval
                    && let Some(aid) = a.get("approvalId").and_then(Value::as_str)
                    && let Some(task_id) = a.get("taskId").and_then(Value::as_str)
                {
                    let (attempt_id, turn_id, summary) =
                        approval_cards.get(aid).cloned().unwrap_or_else(|| {
                            (
                                task_id.to_owned(),
                                "turn-active".to_owned(),
                                a.get("summary")
                                    .and_then(Value::as_str)
                                    .unwrap_or("ToolGate approval")
                                    .to_owned(),
                            )
                        });
                    pending_approvals.insert(
                        SharedString::from(id.to_owned()),
                        PendingApproval {
                            approval_id: SharedString::from(aid.to_owned()),
                            attempt_id: SharedString::from(attempt_id),
                            turn_id: TurnId::new(turn_id),
                            tier: ApprovalTier::ToolGate,
                            reason: NeedsYouReason::ToolApproval,
                            actor: "Boki Main".into(),
                            target: SharedString::from(summary),
                            impact: "Single-shot ToolGate approval from paired desktop Host."
                                .into(),
                            tool_name: None,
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
                            ],
                            allow_always_on_desktop: false,
                        },
                    );
                }

                threads.push(ThreadSummary {
                    id: SharedString::from(id.to_owned()),
                    title: SharedString::from(title.to_owned()),
                    subtitle: SharedString::from(subtitle.to_owned()),
                    kind: if origin == "main" {
                        ThreadKind::Main
                    } else {
                        ThreadKind::Task
                    },
                    status,
                    needs_you_reason,
                    review_seq,
                    unread,
                    active_turn_id,
                    runtime_label: "pi".into(),
                    tool_gate_supported: true,
                });
            }
        }
    }

    let prev_active = state.active_thread_id.clone();
    let board_thread_id = board
        .get("thread")
        .and_then(|t| t.get("threadId"))
        .and_then(Value::as_str)
        .map(|s| SharedString::from(s.to_owned()));
    let next_active = if !prev_active.is_empty() && threads.iter().any(|t| t.id == prev_active) {
        prev_active
    } else if let Some(bt) = board_thread_id
        && threads.iter().any(|t| t.id == bt)
    {
        bt
    } else {
        threads.first().map(|t| t.id.clone()).unwrap_or_default()
    };

    let mut messages = Vec::new();
    let mut server_keys = std::collections::HashSet::new();
    if let Some(thread_obj) = board.get("thread")
        && let Some(tid) = thread_obj.get("threadId").and_then(Value::as_str)
        && let Some(items) = thread_obj.get("items").and_then(Value::as_array)
    {
        for item in items {
            let Some(key) = item.get("key").and_then(Value::as_str) else {
                continue;
            };
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
            let Some(text) = item.get("text").and_then(Value::as_str) else {
                continue;
            };
            let author = match kind {
                "input" => MessageAuthor::Owner,
                "reply" => MessageAuthor::Assistant,
                _ => continue,
            };
            server_keys.insert(key.to_owned());
            messages.push(MessageItem {
                key: MessageKey::new(key.to_owned()),
                thread_id: SharedString::from(tid.to_owned()),
                request_key: None,
                turn_id: None,
                author,
                text: SharedString::from(text.to_owned()),
                delivery_note: None,
                entry_animated: true,
                coalesced: false,
            });
        }
    }

    // Preserve local owner messages whose HostReceipt has not yet returned from `thread.send`.
    for req in &state.pending_requests {
        let awaiting = matches!(
            req.status,
            PendingRequestStatus::InFlight | PendingRequestStatus::Retrying
        );
        if awaiting
            && !server_keys.contains(req.message_key.as_str())
            && !messages.iter().any(|m| {
                m.thread_id == req.thread_id
                    && m.author == MessageAuthor::Owner
                    && m.text == req.text
            })
        {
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

    state.threads = threads;
    state.active_thread_id = next_active;
    state.messages = messages;
    state.pending_approvals = pending_approvals;
    state.approval_in_flight = None;
    state.mobile_connection = MobileConnectionState::Ready;
}

enum MobileCmd {
    Pair {
        endpoint: RemoteEndpoint,
        qr: Box<QrPayload>,
        loopback_override: Option<String>,
    },
    Reconnect {
        active_thread: String,
    },
    Reconcile {
        active_thread: String,
    },
    SendMessage {
        thread_id: String,
        request_key: String,
        message_key: String,
        text: String,
    },
    DecideApproval {
        attempt_id: String,
        approval_id: String,
        approve: bool,
    },
    Unpair,
}

enum MobileUpdate {
    Paired {
        gen_id: u64,
        storage_json: String,
    },
    RouteChanged {
        gen_id: u64,
        label: Option<String>,
    },
    Reconciled {
        gen_id: u64,
        status: Value,
        board: Value,
        cards: Value,
    },
    Receipt {
        gen_id: u64,
        request_key: String,
        reply: Result<String, String>,
    },
    ApprovalRefused {
        gen_id: u64,
        message: String,
    },
    Revoked {
        gen_id: u64,
        message: String,
    },
    Offline {
        gen_id: u64,
        reason: String,
        return_to_pairing: bool,
    },
}

#[derive(Clone)]
struct MobileRemoteBackend {
    store: BokiStore,
    cmd_tx: mpsc::UnboundedSender<MobileCmd>,
    allow_loopback_override: bool,
}

impl StoreBackend for MobileRemoteBackend {
    fn select_thread(&self, thread_id: &str) {
        let _ = self.cmd_tx.send(MobileCmd::Reconcile {
            active_thread: thread_id.to_owned(),
        });
    }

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
        let (req_key, msg_key) = out?;
        let _ = self.cmd_tx.send(MobileCmd::SendMessage {
            thread_id: thread_id.to_owned(),
            request_key: req_key.as_str().to_owned(),
            message_key: msg_key.as_str().to_owned(),
            text: body.trim().to_owned(),
        });
        Ok((req_key, msg_key))
    }

    fn decide_approval(
        &self,
        thread_id: &str,
        approval_id: &str,
        choice_id: &str,
        from_mobile: bool,
    ) -> Result<(), SharedString> {
        let (attempt_id, approve) = self.store.read_untracked(|s| {
            if !from_mobile {
                return Err(SharedString::from("Invalid mobile origin"));
            }
            if !s.mobile_connection.actions_enabled() {
                return Err(SharedString::from("Host state not reconciled"));
            }
            if s.approval_in_flight.is_some() {
                return Err(SharedString::from("Approval request already in flight"));
            }
            let Some(approval) = s.pending_approvals.get(thread_id) else {
                return Err(SharedString::from("No pending approval"));
            };
            if approval.approval_id.as_ref() != approval_id {
                return Err(SharedString::from("Stale approval id"));
            }
            let Some(choice) = approval.choices.iter().find(|c| c.id.as_ref() == choice_id) else {
                return Err(SharedString::from("Unknown approval choice"));
            };
            if choice.desktop_only {
                return Err(SharedString::from("AlwaysAllow is desktop-only"));
            }
            Ok((approval.attempt_id.to_string(), choice.approve))
        })?;

        let approval_id_owned = approval_id.to_owned();
        self.store.update(|s| {
            s.approval_in_flight = Some(SharedString::from(approval_id_owned.clone()));
        });
        let _ = self.cmd_tx.send(MobileCmd::DecideApproval {
            attempt_id,
            approval_id: approval_id_owned,
            approve,
        });
        Ok(())
    }

    fn pair_mobile(&self, tunnel_url: &str, qr_uri: &str) -> Result<(), SharedString> {
        let qr = QrPayload::decode(qr_uri.trim())
            .map_err(|_| SharedString::from("Invalid pairing QR payload"))?;
        let endpoint = resolve_pairing_endpoint(tunnel_url, &qr, self.allow_loopback_override)
            .map_err(|e| SharedString::from(e.to_string()))?;
        let loopback_override = match &endpoint {
            RemoteEndpoint::LoopbackWs { .. } => Some(tunnel_url.trim().to_owned()),
            RemoteEndpoint::LoopbackRelay { port, room_path } => {
                let trimmed = tunnel_url.trim();
                if trimmed.is_empty() {
                    Some(format!("http://127.0.0.1:{port}{room_path}"))
                } else {
                    Some(trimmed.to_owned())
                }
            }
            RemoteEndpoint::Wss(_) => None,
        };

        self.store.update(|s| {
            s.mobile_connection = MobileConnectionState::Reconciling;
            s.mobile_screen = MobileScreen::Chat;
            s.last_notice = None;
        });
        let _ = self.cmd_tx.send(MobileCmd::Pair {
            endpoint,
            qr: Box::new(qr),
            loopback_override,
        });
        Ok(())
    }

    fn request_mobile_sync(&self) {
        let active_thread = self
            .store
            .read_untracked(|s| s.active_thread_id.to_string());
        if self.store.read_untracked(|s| s.has_saved_mobile_pairing) {
            self.store
                .update(|s| s.mobile_connection = MobileConnectionState::Reconciling);
            let _ = self.cmd_tx.send(MobileCmd::Reconcile { active_thread });
        }
    }

    fn unpair_mobile(&self) {
        let _ = self.cmd_tx.send(MobileCmd::Unpair);
        Storage::remove_item(MOBILE_PAIRING_STORAGE_KEY);
        self.store.update(|s| *s = BokiState::new_mobile_unpaired());
    }
}

async fn run_reconcile(
    conn: &PhoneConnection,
    active_thread: &str,
) -> Result<(Value, Value, Value), Result<String, ClientError>> {
    let thread_param = if active_thread.is_empty() {
        json!({})
    } else {
        json!({ "threadId": active_thread })
    };
    let status = conn.call("status", json!({})).await.map_err(Err)?;
    let board = conn.call("board.view", thread_param).await.map_err(Err)?;
    let cards = conn.call("activity.cards", json!({})).await.map_err(Err)?;
    if status.get("ok").and_then(Value::as_bool) != Some(true)
        || board.get("ok").and_then(Value::as_bool) != Some(true)
        || cards.get("ok").and_then(Value::as_bool) != Some(true)
    {
        return Err(Ok("Host rejected reconciliation request".to_owned()));
    }
    Ok((
        status.get("result").cloned().unwrap_or(Value::Null),
        board.get("result").cloned().unwrap_or(Value::Null),
        cards.get("result").cloned().unwrap_or(Value::Null),
    ))
}

fn endpoint_is_relay(endpoint: &RemoteEndpoint) -> bool {
    match endpoint {
        RemoteEndpoint::LoopbackRelay { .. } => true,
        RemoteEndpoint::LoopbackWs { .. } => false,
        RemoteEndpoint::Wss(url) => url.path().contains("/relay/v1/room/"),
    }
}

fn route_display_label(route: ActiveTransportRoute, is_relay: bool) -> &'static str {
    match route {
        ActiveTransportRoute::TunnelOrRelay if is_relay => "Relay",
        ActiveTransportRoute::TunnelOrRelay => "Tunnel",
        ActiveTransportRoute::LanDirect(_) => "LAN Direct",
        ActiveTransportRoute::TailnetDirect(_) => "Tailnet",
    }
}

fn spawn_route_forwarder(
    mut route_rx: tokio::sync::watch::Receiver<ActiveTransportRoute>,
    gen_id: u64,
    is_relay: bool,
    upd_tx: mpsc::UnboundedSender<MobileUpdate>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let initial = route_display_label(*route_rx.borrow(), is_relay).to_owned();
        let _ = upd_tx.send(MobileUpdate::RouteChanged {
            gen_id,
            label: Some(initial),
        });
        while route_rx.changed().await.is_ok() {
            let label = route_display_label(*route_rx.borrow(), is_relay).to_owned();
            let _ = upd_tx.send(MobileUpdate::RouteChanged {
                gen_id,
                label: Some(label),
            });
        }
    })
}

fn spawn_inbound_forwarder(
    mut rx: mpsc::UnboundedReceiver<PhoneInbound>,
    gen_id: u64,
    active_thread: String,
    upd_tx: mpsc::UnboundedSender<MobileUpdate>,
    cmd_tx: mpsc::UnboundedSender<MobileCmd>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(inbound) = rx.recv().await {
            match inbound {
                PhoneInbound::Event(_) => {
                    let _ = cmd_tx.send(MobileCmd::Reconcile {
                        active_thread: active_thread.clone(),
                    });
                }
                PhoneInbound::Revoked { .. } => {
                    let _ = upd_tx.send(MobileUpdate::Revoked {
                        gen_id,
                        message: "Device pairing was revoked by Desktop.".to_owned(),
                    });
                    break;
                }
                PhoneInbound::Closed => {
                    let _ = upd_tx.send(MobileUpdate::Offline {
                        gen_id,
                        reason: "Connection closed".to_owned(),
                        return_to_pairing: false,
                    });
                    break;
                }
            }
        }
    })
}

/// Attaches the live root-owned [`MobileRemoteBackend`] onto `store` and restores any saved
/// pairing from NSH `Storage`.
pub fn attach_mobile_backend(store: BokiStore) {
    let saved: Option<SavedPairing> = Storage::get_item(MOBILE_PAIRING_STORAGE_KEY)
        .and_then(|raw| StoredPhonePairing::from_json(&raw).ok());
    let has_saved = saved.is_some();
    let allow_loopback_override = cfg!(debug_assertions);
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<MobileCmd>();
    let (upd_tx, mut upd_rx) = mpsc::unbounded_channel::<MobileUpdate>();

    store.attach_backend(Rc::new(MobileRemoteBackend {
        store,
        cmd_tx: cmd_tx.clone(),
        allow_loopback_override,
    }));

    let worker_cmd_tx = cmd_tx.clone();
    let last_lifecycle = stored((Lifecycle::Active, 0u32));

    let task = spawn(async move {
        let _worker = background(async move {
            let mut gen_id = 0u64;
            let mut active_conn: Option<PhoneConnection> = None;
            let mut active_pairing: Option<SavedPairing> = saved;
            let mut inbound_handle: Option<tokio::task::JoinHandle<()>> = None;
            let mut route_handle: Option<tokio::task::JoinHandle<()>> = None;
            let mut last_thread = String::new();

            let teardown =
                |conn: &mut Option<PhoneConnection>,
                 handle: &mut Option<tokio::task::JoinHandle<()>>,
                 route_h: &mut Option<tokio::task::JoinHandle<()>>| {
                    if let Some(h) = route_h.take() {
                        h.abort();
                    }
                    if let Some(h) = handle.take() {
                        h.abort();
                    }
                    if let Some(c) = conn.take() {
                        c.close();
                    }
                };

            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    MobileCmd::Pair {
                        endpoint,
                        qr,
                        loopback_override,
                    } => {
                        gen_id = gen_id.saturating_add(1);
                        let my_gen = gen_id;
                        teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
                        let is_relay = endpoint_is_relay(&endpoint);
                        let pair_res = async {
                            let (signing_key, keys) = generate_phone_keypair();
                            let paired =
                                pair_with_host(&endpoint, &qr, &keys, "Boki Mobile", now_unix_ms())
                                    .await?;
                            let stored_rec = StoredPhonePairing::new(
                                &signing_key,
                                paired.clone(),
                                loopback_override.clone(),
                            );
                            let storage_json = stored_rec.to_json_zeroizing()?.to_string();
                            let (conn, rx) =
                                connect_managed(&endpoint, &paired, Arc::clone(&keys), true)
                                    .await?;
                            Ok::<_, ClientError>((
                                (keys, paired, loopback_override),
                                storage_json,
                                conn,
                                rx,
                            ))
                        }
                        .await;
                        match pair_res {
                            Ok((pairing_rec, storage_json, conn, rx)) => {
                                active_pairing = Some(pairing_rec);
                                active_conn = Some(conn.clone());
                                let _ = upd_tx.send(MobileUpdate::Paired {
                                    gen_id: my_gen,
                                    storage_json,
                                });
                                inbound_handle = Some(spawn_inbound_forwarder(
                                    rx,
                                    my_gen,
                                    last_thread.clone(),
                                    upd_tx.clone(),
                                    worker_cmd_tx.clone(),
                                ));
                                route_handle = Some(spawn_route_forwarder(
                                    conn.subscribe_route(),
                                    my_gen,
                                    is_relay,
                                    upd_tx.clone(),
                                ));
                                match run_reconcile(&conn, &last_thread).await {
                                    Ok((status, board, cards)) => {
                                        if let Some(tid) = board
                                            .get("thread")
                                            .and_then(|t| t.get("threadId"))
                                            .and_then(Value::as_str)
                                        {
                                            last_thread = tid.to_owned();
                                        }
                                        let _ = upd_tx.send(MobileUpdate::Reconciled {
                                            gen_id: my_gen,
                                            status,
                                            board,
                                            cards,
                                        });
                                    }
                                    Err(Err(ClientError::Revoked { .. })) => {
                                        teardown(
                                            &mut active_conn,
                                            &mut inbound_handle,
                                            &mut route_handle,
                                        );
                                        active_pairing = None;
                                        let _ = upd_tx.send(MobileUpdate::Revoked {
                                            gen_id: my_gen,
                                            message: "Device pairing was revoked by Desktop."
                                                .to_owned(),
                                        });
                                    }
                                    Err(Err(err)) => {
                                        teardown(
                                            &mut active_conn,
                                            &mut inbound_handle,
                                            &mut route_handle,
                                        );
                                        let _ = upd_tx.send(MobileUpdate::Offline {
                                            gen_id: my_gen,
                                            reason: err.to_string(),
                                            return_to_pairing: false,
                                        });
                                    }
                                    Err(Ok(reason)) => {
                                        teardown(
                                            &mut active_conn,
                                            &mut inbound_handle,
                                            &mut route_handle,
                                        );
                                        let _ = upd_tx.send(MobileUpdate::Offline {
                                            gen_id: my_gen,
                                            reason,
                                            return_to_pairing: false,
                                        });
                                    }
                                }
                            }
                            Err(ClientError::Revoked { .. }) => {
                                active_pairing = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "Device pairing was revoked by Desktop.".to_owned(),
                                });
                            }
                            Err(err) => {
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id: my_gen,
                                    reason: err.to_string(),
                                    return_to_pairing: true,
                                });
                            }
                        }
                    }
                    MobileCmd::Reconnect { active_thread } => {
                        let Some((keys, paired, loopback_override)) = active_pairing.clone() else {
                            continue;
                        };
                        gen_id = gen_id.saturating_add(1);
                        let my_gen = gen_id;
                        if !active_thread.is_empty() {
                            last_thread = active_thread;
                        }
                        teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
                        let endpoint = match resolve_paired_endpoint(
                            loopback_override.as_deref(),
                            &paired,
                            allow_loopback_override,
                        ) {
                            Ok(ep) => ep,
                            Err(err) => {
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id: my_gen,
                                    reason: err.to_string(),
                                    return_to_pairing: false,
                                });
                                continue;
                            }
                        };
                        let is_relay = endpoint_is_relay(&endpoint);
                        match connect_managed(&endpoint, &paired, keys, true).await {
                            Ok((conn, rx)) => {
                                active_conn = Some(conn.clone());
                                inbound_handle = Some(spawn_inbound_forwarder(
                                    rx,
                                    my_gen,
                                    last_thread.clone(),
                                    upd_tx.clone(),
                                    worker_cmd_tx.clone(),
                                ));
                                route_handle = Some(spawn_route_forwarder(
                                    conn.subscribe_route(),
                                    my_gen,
                                    is_relay,
                                    upd_tx.clone(),
                                ));
                                match run_reconcile(&conn, &last_thread).await {
                                    Ok((status, board, cards)) => {
                                        let _ = upd_tx.send(MobileUpdate::Reconciled {
                                            gen_id: my_gen,
                                            status,
                                            board,
                                            cards,
                                        });
                                    }
                                    Err(Err(ClientError::Revoked { .. })) => {
                                        teardown(
                                            &mut active_conn,
                                            &mut inbound_handle,
                                            &mut route_handle,
                                        );
                                        active_pairing = None;
                                        let _ = upd_tx.send(MobileUpdate::Revoked {
                                            gen_id: my_gen,
                                            message: "Device pairing was revoked by Desktop."
                                                .to_owned(),
                                        });
                                    }
                                    Err(Err(err)) => {
                                        teardown(
                                            &mut active_conn,
                                            &mut inbound_handle,
                                            &mut route_handle,
                                        );
                                        let _ = upd_tx.send(MobileUpdate::Offline {
                                            gen_id: my_gen,
                                            reason: err.to_string(),
                                            return_to_pairing: false,
                                        });
                                    }
                                    Err(Ok(reason)) => {
                                        teardown(
                                            &mut active_conn,
                                            &mut inbound_handle,
                                            &mut route_handle,
                                        );
                                        let _ = upd_tx.send(MobileUpdate::Offline {
                                            gen_id: my_gen,
                                            reason,
                                            return_to_pairing: false,
                                        });
                                    }
                                }
                            }
                            Err(ClientError::Revoked { .. }) => {
                                active_pairing = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "Device pairing was revoked by Desktop.".to_owned(),
                                });
                            }
                            Err(err) => {
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id: my_gen,
                                    reason: err.to_string(),
                                    return_to_pairing: false,
                                });
                            }
                        }
                    }
                    MobileCmd::Reconcile { active_thread } => {
                        if !active_thread.is_empty() {
                            last_thread = active_thread;
                        }
                        let Some(conn) = active_conn.clone() else {
                            let _ = worker_cmd_tx.send(MobileCmd::Reconnect {
                                active_thread: last_thread.clone(),
                            });
                            continue;
                        };
                        let my_gen = gen_id;
                        match run_reconcile(&conn, &last_thread).await {
                            Ok((status, board, cards)) => {
                                let _ = upd_tx.send(MobileUpdate::Reconciled {
                                    gen_id: my_gen,
                                    status,
                                    board,
                                    cards,
                                });
                            }
                            Err(Err(ClientError::Revoked { .. })) => {
                                teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
                                active_pairing = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "Device pairing was revoked by Desktop.".to_owned(),
                                });
                            }
                            Err(Err(err)) => {
                                teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id: my_gen,
                                    reason: err.to_string(),
                                    return_to_pairing: false,
                                });
                            }
                            Err(Ok(reason)) => {
                                teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id: my_gen,
                                    reason,
                                    return_to_pairing: false,
                                });
                            }
                        }
                    }
                    MobileCmd::SendMessage {
                        thread_id,
                        request_key,
                        message_key,
                        text,
                    } => {
                        let Some(conn) = active_conn.clone() else {
                            continue;
                        };
                        let my_gen = gen_id;
                        let params = json!({
                            "threadId": thread_id,
                            "requestKey": request_key,
                            "messageKey": message_key,
                            "text": text,
                        });
                        match conn.call("thread.send", params).await {
                            Ok(val) => {
                                if val.get("ok").and_then(Value::as_bool) == Some(true)
                                    && let Some(turn_id) = val
                                        .get("result")
                                        .and_then(|r| r.get("turnId"))
                                        .and_then(Value::as_str)
                                {
                                    let _ = upd_tx.send(MobileUpdate::Receipt {
                                        gen_id: my_gen,
                                        request_key,
                                        reply: Ok(turn_id.to_owned()),
                                    });
                                    let _ = worker_cmd_tx.send(MobileCmd::Reconcile {
                                        active_thread: thread_id,
                                    });
                                } else {
                                    let reason = val
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("Host rejected message")
                                        .to_owned();
                                    let _ = upd_tx.send(MobileUpdate::Receipt {
                                        gen_id: my_gen,
                                        request_key,
                                        reply: Err(reason),
                                    });
                                }
                            }
                            Err(ClientError::Revoked { .. }) => {
                                teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
                                active_pairing = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "Device pairing was revoked by Desktop.".to_owned(),
                                });
                            }
                            Err(err) => {
                                teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id: my_gen,
                                    reason: err.to_string(),
                                    return_to_pairing: false,
                                });
                            }
                        }
                    }
                    MobileCmd::DecideApproval {
                        attempt_id,
                        approval_id,
                        approve,
                    } => {
                        let Some(conn) = active_conn.clone() else {
                            let _ = upd_tx.send(MobileUpdate::ApprovalRefused {
                                gen_id,
                                message: "Not connected to Host".to_owned(),
                            });
                            continue;
                        };
                        let my_gen = gen_id;
                        let method = if approve {
                            "activity.approve"
                        } else {
                            "activity.reject"
                        };
                        let params = json!({
                            "attemptId": attempt_id,
                            "approvalId": approval_id,
                        });
                        match conn.call(method, params).await {
                            Ok(val) if val.get("ok").and_then(Value::as_bool) == Some(true) => {
                                let _ = worker_cmd_tx.send(MobileCmd::Reconcile {
                                    active_thread: last_thread.clone(),
                                });
                            }
                            Ok(val) => {
                                let msg = val
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Approval decision refused by Host")
                                    .to_owned();
                                let _ = upd_tx.send(MobileUpdate::ApprovalRefused {
                                    gen_id: my_gen,
                                    message: msg,
                                });
                            }
                            Err(ClientError::Revoked { .. }) => {
                                teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
                                active_pairing = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "Device pairing was revoked by Desktop.".to_owned(),
                                });
                            }
                            Err(err) => {
                                // Non-optimistic: do NOT auto-resend; mark offline until explicit Sync / foreground.
                                teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id: my_gen,
                                    reason: err.to_string(),
                                    return_to_pairing: false,
                                });
                            }
                        }
                    }
                    MobileCmd::Unpair => {
                        gen_id = gen_id.saturating_add(1);
                        teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
                        active_pairing = None;
                        last_thread.clear();
                    }
                }
            }
            teardown(&mut active_conn, &mut inbound_handle, &mut route_handle);
        });

        let mut applied_gen = 0u64;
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
                MobileUpdate::Paired {
                    gen_id,
                    storage_json,
                } => {
                    if gen_id < applied_gen {
                        continue;
                    }
                    applied_gen = gen_id;
                    let _ = Storage::set_item(MOBILE_PAIRING_STORAGE_KEY, &storage_json);
                    nsh_design::toast_clear();
                    store.update(|s| {
                        s.has_saved_mobile_pairing = true;
                        s.mobile_pairing_code = SharedString::default();
                    });
                }
                MobileUpdate::RouteChanged { gen_id, label } => {
                    if gen_id < applied_gen {
                        continue;
                    }
                    store.update(|s| {
                        s.mobile_route_label = label.map(SharedString::from);
                    });
                }
                MobileUpdate::Reconciled {
                    gen_id,
                    status,
                    board,
                    cards,
                } => {
                    if gen_id < applied_gen {
                        continue;
                    }
                    applied_gen = gen_id;
                    store.update(|s| {
                        apply_remote_snapshot_to_state(s, &status, &board, &cards);
                    });
                }
                MobileUpdate::Receipt {
                    gen_id,
                    request_key,
                    reply,
                } => {
                    if gen_id < applied_gen {
                        continue;
                    }
                    let mapped = match reply {
                        Ok(turn_id) => ReceiptReply::Turn(TurnId::new(turn_id)),
                        Err(reason) => ReceiptReply::Rejected {
                            reason: SharedString::from(reason),
                        },
                    };
                    store.apply_receipt(HostReceipt {
                        request_key: RequestKey::new(request_key),
                        reply: mapped,
                    });
                }
                MobileUpdate::ApprovalRefused { gen_id, message } => {
                    if gen_id < applied_gen {
                        continue;
                    }
                    store.update(|s| {
                        s.approval_in_flight = None;
                        s.last_notice = Some(SharedString::from(message));
                    });
                }
                MobileUpdate::Revoked { gen_id, message } => {
                    if gen_id < applied_gen {
                        continue;
                    }
                    applied_gen = gen_id;
                    Storage::remove_item(MOBILE_PAIRING_STORAGE_KEY);
                    store.update(|s| {
                        s.has_saved_mobile_pairing = false;
                        s.pending_approvals.clear();
                        s.approval_in_flight = None;
                        s.mobile_connection = MobileConnectionState::Revoked;
                        s.mobile_route_label = None;
                        s.last_notice = Some(SharedString::from(message));
                    });
                }
                MobileUpdate::Offline {
                    gen_id,
                    reason,
                    return_to_pairing,
                } => {
                    if gen_id < applied_gen {
                        continue;
                    }
                    applied_gen = gen_id;
                    store.update(|s| {
                        s.approval_in_flight = None;
                        s.mobile_connection = MobileConnectionState::Offline {
                            reason: SharedString::from(reason),
                        };
                        s.mobile_route_label = None;
                        if return_to_pairing {
                            s.mobile_screen = MobileScreen::Pairing;
                        }
                    });
                }
            }
        }
    });

    if has_saved {
        let _ = cmd_tx.send(MobileCmd::Reconnect {
            active_thread: String::new(),
        });
    }

    let lc_cmd_tx = cmd_tx.clone();
    effect(move || {
        let lc = lifecycle();
        let wk = wake_count();
        let prev = last_lifecycle.get();
        last_lifecycle.replace((lc, wk));
        let resumed = prev.0 == Lifecycle::Background && lc == Lifecycle::Active;
        let woke = wk > prev.1;
        if (resumed || woke) && store.read_untracked(|s| s.has_saved_mobile_pairing) {
            store.update(|s| {
                s.mobile_connection = MobileConnectionState::Reconciling;
                s.approval_in_flight = None;
            });
            let active_thread = store.read_untracked(|s| s.active_thread_id.to_string());
            let _ = lc_cmd_tx.send(MobileCmd::Reconnect { active_thread });
        }
    });

    let wd_cmd_tx = cmd_tx.clone();
    set_interval(Duration::from_secs(1), move || {
        if !store.read_untracked(|s| s.mobile_connection.actions_enabled()) {
            return;
        }
        let retries = store.tick_watchdog(unix_ms() as u64);
        for req_key in retries {
            let pending = store.read_untracked(|s| {
                s.pending_requests
                    .iter()
                    .find(|r| r.request_key == req_key)
                    .map(|r| (r.thread_id.clone(), r.message_key.clone(), r.text.clone()))
            });
            if let Some((tid, mkey, text)) = pending {
                let _ = wd_cmd_tx.send(MobileCmd::SendMessage {
                    thread_id: tid.to_string(),
                    request_key: req_key.as_str().to_owned(),
                    message_key: mkey.as_str().to_owned(),
                    text: text.to_string(),
                });
            }
        }
    });

    cleanup(move || {
        drop(cmd_tx);
        task.cancel();
    });
}
