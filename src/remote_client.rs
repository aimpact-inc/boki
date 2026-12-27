//! Live mobile remote backend wiring `byok_remote` (`QrPayload`, `resolve_pairing_endpoint`,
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use byok_remote::{
    ActiveTransportRoute, ClientError, PhoneConnection, PhoneInbound, RemoteEndpoint,
    StoredPhonePairing, connect_managed, generate_phone_keypair, now_unix_ms, pair_with_host,
    resolve_paired_endpoint, resolve_pairing_endpoint,
};
use byok_wire::direct_channel::{PairedHost, PhoneKeys, QrPayload};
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
            state.last_notice = Some("The saved pairing no longer works. Pair again.".into());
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
    let mut approval_cards = HashMap::new();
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
                        approval_cards.insert((task_id, aid), (turn_id.clone(), summary));
                    }
                }
            }
        }
    }

    let viewed_cancellable: Option<(String, TurnId)> = board.get("thread").and_then(|thread_obj| {
        let tid = thread_obj.get("threadId").and_then(Value::as_str)?;
        let turn_id = thread_obj
            .get("cancellable")
            .and_then(Value::as_array)
            .and_then(|arr| arr.iter().find_map(Value::as_str))
            .filter(|id| !id.is_empty())?;
        Some((tid.to_owned(), TurnId::new(turn_id.to_owned())))
    });

    let names = board["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| Some((b["id"].as_str()?, b["name"].as_str()?)))
        .collect::<HashMap<_, _>>();
    state.remote_speakers.clear();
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
                if let Some(name) = t["botId"].as_str().and_then(|id| names.get(id)) {
                    state
                        .remote_speakers
                        .insert(id.to_owned().into(), (*name).to_owned().into());
                }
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
                    .and_then(|a| {
                        approval_cards.get(&(a["taskId"].as_str()?, a["approvalId"].as_str()?))
                    })
                    .map(|(turn_id, _)| TurnId::new(turn_id.clone()))
                    .or_else(|| {
                        viewed_cancellable
                            .as_ref()
                            .filter(|(tid, _)| tid == id)
                            .map(|(_, turn_id)| turn_id.clone())
                    });

                if let Some(a) = first_approval
                    && let Some(aid) = a.get("approvalId").and_then(Value::as_str)
                    && let Some(task_id) = a.get("taskId").and_then(Value::as_str)
                    && let Some((turn_id, summary)) = approval_cards.get(&(task_id, aid)).cloned()
                    && let Some(actor) = t.get("botId").and_then(Value::as_str)
                {
                    pending_approvals.insert(
                        SharedString::from(id.to_owned()),
                        PendingApproval {
                            approval_id: SharedString::from(aid.to_owned()),
                            attempt_id: SharedString::from(task_id.to_owned()),
                            turn_id: TurnId::new(turn_id),
                            tier: ApprovalTier::ToolGate,
                            reason: NeedsYouReason::ToolApproval,
                            actor: SharedString::from(format!("@{actor}")),
                            target: SharedString::from(summary),
                            impact: SharedString::default(),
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
    state.messages = messages.into();
    state.pending_approvals = pending_approvals;
    state.approval_in_flight = None;
    state.mobile_connection = MobileConnectionState::Ready;
}

const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const REMOTE_RPC_TIMEOUT: Duration = Duration::from_secs(15);

/// Bounded exponential reconnect backoff delay (1s, 2s, 4s, 8s, capped at 15s).
pub fn mobile_reconnect_backoff_delay(attempt: u32) -> Duration {
    match attempt {
        0 | 1 => Duration::from_secs(1),
        2 => Duration::from_secs(2),
        3 => Duration::from_secs(4),
        4 => Duration::from_secs(8),
        _ => Duration::from_secs(15),
    }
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
    ConnectionClosed {
        gen_id: u64,
    },
    AutoReconnect {
        gen_id: u64,
        attempt: u32,
    },
    Reconcile {
        active_thread: String,
        from_gen: Option<u64>,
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
    CancelTurn {
        thread_id: String,
        turn_id: String,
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
        route_label: String,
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
            from_gen: None,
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
                return Err(SharedString::from("Still catching up with your computer."));
            }
            if s.approval_in_flight.is_some() {
                return Err(SharedString::from("Your last answer is still on its way."));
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
            if choice.desktop_only {
                return Err(SharedString::from(
                    "That can only be done on your computer.",
                ));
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
        let qr = QrPayload::decode(qr_uri.trim()).map_err(|_| {
            SharedString::from("That code doesn’t work. Copy it again from your computer.")
        })?;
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
        let (has_pairing, active_thread, ready) = self.store.read_untracked(|s| {
            (
                s.has_saved_mobile_pairing,
                s.active_thread_id.to_string(),
                s.mobile_connection.actions_enabled(),
            )
        });
        if has_pairing {
            self.store
                .update(|s| s.mobile_connection = MobileConnectionState::Reconciling);
            let cmd = if ready {
                MobileCmd::Reconcile {
                    active_thread,
                    from_gen: None,
                }
            } else {
                MobileCmd::Reconnect { active_thread }
            };
            let _ = self.cmd_tx.send(cmd);
        }
    }

    fn unpair_mobile(&self) {
        let _ = self.cmd_tx.send(MobileCmd::Unpair);
        Storage::remove_item(MOBILE_PAIRING_STORAGE_KEY);
        self.store.update(|s| *s = BokiState::new_mobile_unpaired());
    }

    fn cancel_turn(&self, thread_id: &str, turn_id: &str) {
        if !self
            .store
            .read_untracked(|s| s.mobile_connection.actions_enabled())
        {
            return;
        }
        let _ = self.cmd_tx.send(MobileCmd::CancelTurn {
            thread_id: thread_id.to_owned(),
            turn_id: turn_id.to_owned(),
        });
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
    let res = tokio::time::timeout(REMOTE_RPC_TIMEOUT, async {
        let status = conn.call("status", json!({})).await.map_err(Err)?;
        let board = conn.call("board.view", thread_param).await.map_err(Err)?;
        let cards = conn.call("activity.cards", json!({})).await.map_err(Err)?;
        if status.get("ok").and_then(Value::as_bool) != Some(true)
            || board.get("ok").and_then(Value::as_bool) != Some(true)
            || cards.get("ok").and_then(Value::as_bool) != Some(true)
        {
            return Err(Ok("Your computer didn’t accept that.".to_owned()));
        }
        Ok((
            status.get("result").cloned().unwrap_or(Value::Null),
            board.get("result").cloned().unwrap_or(Value::Null),
            cards.get("result").cloned().unwrap_or(Value::Null),
        ))
    })
    .await;
    match res {
        Ok(inner) => inner,
        Err(_) => Err(Ok("Your computer took too long to answer.".to_owned())),
    }
}

fn set_last_thread(
    last_thread: &mut String,
    last_thread_tx: &tokio::sync::watch::Sender<String>,
    next: &str,
) {
    if last_thread.as_str() != next {
        *last_thread = next.to_owned();
    }
    last_thread_tx.send_if_modified(|cur| {
        if cur.as_str() != next {
            *cur = next.to_owned();
            true
        } else {
            false
        }
    });
}

fn update_last_thread(
    last_thread: &mut String,
    last_thread_tx: &tokio::sync::watch::Sender<String>,
    board: &Value,
) {
    if let Some(tid) = board
        .get("thread")
        .and_then(|t| t.get("threadId"))
        .and_then(Value::as_str)
    {
        set_last_thread(last_thread, last_thread_tx, tid);
    }
}

fn should_handle_reconcile(from_gen: Option<u64>, current_gen: u64, has_conn: bool) -> bool {
    if from_gen.is_some_and(|g| g != current_gen) {
        return false;
    }
    has_conn
}

fn arm_auto_reconnect(
    cmd_tx: &mpsc::UnboundedSender<MobileCmd>,
    gen_id: &mut u64,
    scheduled_gen: &mut Option<u64>,
    attempt: u32,
) -> bool {
    if *scheduled_gen == Some(*gen_id) {
        return false;
    }
    *gen_id = gen_id.saturating_add(1);
    let next_gen = *gen_id;
    *scheduled_gen = Some(next_gen);
    schedule_auto_reconnect(cmd_tx.clone(), next_gen, attempt);
    true
}

fn schedule_auto_reconnect(cmd_tx: mpsc::UnboundedSender<MobileCmd>, gen_id: u64, attempt: u32) {
    let delay = mobile_reconnect_backoff_delay(attempt);
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let _ = cmd_tx.send(MobileCmd::AutoReconnect { gen_id, attempt });
    });
}

enum ConnectReconcileOutcome {
    Ready {
        conn: PhoneConnection,
        rx: mpsc::UnboundedReceiver<PhoneInbound>,
        is_relay: bool,
        snapshot: Box<(Value, Value, Value)>,
    },
    Revoked,
    Failed(String),
}

async fn connect_and_reconcile(
    endpoint: &RemoteEndpoint,
    paired: &PairedHost,
    keys: Arc<PhoneKeys>,
    active_thread: &str,
) -> ConnectReconcileOutcome {
    let is_relay = endpoint_is_relay(endpoint);
    let (conn, rx) = match tokio::time::timeout(
        REMOTE_CONNECT_TIMEOUT,
        connect_managed(endpoint, paired, keys, true),
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(ClientError::Revoked { .. })) => return ConnectReconcileOutcome::Revoked,
        Ok(Err(err)) => return ConnectReconcileOutcome::Failed(err.to_string()),
        Err(_) => {
            return ConnectReconcileOutcome::Failed(
                "Your computer took too long to answer.".to_owned(),
            );
        }
    };
    match run_reconcile(&conn, active_thread).await {
        Ok((status, board, cards)) => ConnectReconcileOutcome::Ready {
            conn,
            rx,
            is_relay,
            snapshot: Box::new((status, board, cards)),
        },
        Err(Err(ClientError::Revoked { .. })) => {
            conn.close();
            ConnectReconcileOutcome::Revoked
        }
        Err(Err(err)) => {
            conn.close();
            ConnectReconcileOutcome::Failed(err.to_string())
        }
        Err(Ok(reason)) => {
            conn.close();
            ConnectReconcileOutcome::Failed(reason)
        }
    }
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
        while route_rx.changed().await.is_ok() {
            let label = route_display_label(*route_rx.borrow_and_update(), is_relay).to_owned();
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
    last_thread_rx: tokio::sync::watch::Receiver<String>,
    reconcile_queued: Arc<AtomicBool>,
    upd_tx: mpsc::UnboundedSender<MobileUpdate>,
    cmd_tx: mpsc::UnboundedSender<MobileCmd>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(inbound) = rx.recv().await {
            match inbound {
                PhoneInbound::Event(_) => {
                    if !reconcile_queued.swap(true, Ordering::AcqRel) {
                        let active_thread = last_thread_rx.borrow().clone();
                        let _ = cmd_tx.send(MobileCmd::Reconcile {
                            active_thread,
                            from_gen: Some(gen_id),
                        });
                    }
                }
                PhoneInbound::Revoked { .. } => {
                    let _ = upd_tx.send(MobileUpdate::Revoked {
                        gen_id,
                        message: "This phone was removed. Pair it again to come back.".to_owned(),
                    });
                    break;
                }
                PhoneInbound::Closed => {
                    let _ = cmd_tx.send(MobileCmd::ConnectionClosed { gen_id });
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
            let mut active_is_relay = false;
            let mut active_reconcile_queued = Arc::new(AtomicBool::new(false));
            let mut reconnect_scheduled_gen: Option<u64> = None;
            let mut active_pairing: Option<SavedPairing> = saved;
            let mut inbound_handle: Option<tokio::task::JoinHandle<()>> = None;
            let mut route_handle: Option<tokio::task::JoinHandle<()>> = None;
            let mut last_thread = String::new();
            let (last_thread_tx, last_thread_rx) = tokio::sync::watch::channel(String::new());

            let teardown = |conn: &mut Option<PhoneConnection>,
                            handle: &mut Option<tokio::task::JoinHandle<()>>,
                            route_h: &mut Option<tokio::task::JoinHandle<()>>,
                            is_relay_flag: &mut bool,
                            queued_flag: &Arc<AtomicBool>| {
                queued_flag.store(true, Ordering::Release);
                *is_relay_flag = false;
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
                        reconnect_scheduled_gen = None;
                        teardown(
                            &mut active_conn,
                            &mut inbound_handle,
                            &mut route_handle,
                            &mut active_is_relay,
                            &active_reconcile_queued,
                        );
                        let is_relay = endpoint_is_relay(&endpoint);
                        let pair_res = async {
                            let (signing_key, keys) = generate_phone_keypair();
                            let paired = tokio::time::timeout(
                                REMOTE_CONNECT_TIMEOUT,
                                pair_with_host(&endpoint, &qr, &keys, "Boki Mobile", now_unix_ms()),
                            )
                            .await
                            .map_err(|_| Ok("Your computer took too long to answer.".to_owned()))?
                            .map_err(Err)?;
                            let stored_rec = StoredPhonePairing::new(
                                &signing_key,
                                paired.clone(),
                                loopback_override.clone(),
                            );
                            let storage_json =
                                stored_rec.to_json_zeroizing().map_err(Err)?.to_string();
                            let (conn, rx) = tokio::time::timeout(
                                REMOTE_CONNECT_TIMEOUT,
                                connect_managed(&endpoint, &paired, Arc::clone(&keys), true),
                            )
                            .await
                            .map_err(|_| Ok("Your computer took too long to answer.".to_owned()))?
                            .map_err(Err)?;
                            Ok::<_, Result<String, ClientError>>((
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
                                let _ = upd_tx.send(MobileUpdate::Paired {
                                    gen_id: my_gen,
                                    storage_json,
                                });
                                match run_reconcile(&conn, &last_thread).await {
                                    Ok((status, board, cards)) => {
                                        update_last_thread(
                                            &mut last_thread,
                                            &last_thread_tx,
                                            &board,
                                        );
                                        let mut route_rx = conn.subscribe_route();
                                        let route_label = route_display_label(
                                            *route_rx.borrow_and_update(),
                                            is_relay,
                                        )
                                        .to_owned();
                                        let reconcile_queued = Arc::new(AtomicBool::new(false));
                                        active_conn = Some(conn.clone());
                                        active_is_relay = is_relay;
                                        active_reconcile_queued = Arc::clone(&reconcile_queued);
                                        inbound_handle = Some(spawn_inbound_forwarder(
                                            rx,
                                            my_gen,
                                            last_thread_rx.clone(),
                                            reconcile_queued,
                                            upd_tx.clone(),
                                            worker_cmd_tx.clone(),
                                        ));
                                        route_handle = Some(spawn_route_forwarder(
                                            route_rx,
                                            my_gen,
                                            is_relay,
                                            upd_tx.clone(),
                                        ));
                                        let _ = upd_tx.send(MobileUpdate::Reconciled {
                                            gen_id: my_gen,
                                            route_label,
                                            status,
                                            board,
                                            cards,
                                        });
                                    }
                                    Err(Err(ClientError::Revoked { .. })) => {
                                        conn.close();
                                        active_pairing = None;
                                        reconnect_scheduled_gen = None;
                                        let _ = upd_tx.send(MobileUpdate::Revoked {
                                            gen_id: my_gen,
                                            message: "This phone was removed. Pair it again to come back."
                                                .to_owned(),
                                        });
                                    }
                                    Err(Err(err)) => {
                                        conn.close();
                                        if active_pairing.is_some() {
                                            arm_auto_reconnect(
                                                &worker_cmd_tx,
                                                &mut gen_id,
                                                &mut reconnect_scheduled_gen,
                                                1,
                                            );
                                        }
                                        let _ = upd_tx.send(MobileUpdate::Offline {
                                            gen_id,
                                            reason: err.to_string(),
                                            return_to_pairing: false,
                                        });
                                    }
                                    Err(Ok(reason)) => {
                                        conn.close();
                                        if active_pairing.is_some() {
                                            arm_auto_reconnect(
                                                &worker_cmd_tx,
                                                &mut gen_id,
                                                &mut reconnect_scheduled_gen,
                                                1,
                                            );
                                        }
                                        let _ = upd_tx.send(MobileUpdate::Offline {
                                            gen_id,
                                            reason,
                                            return_to_pairing: false,
                                        });
                                    }
                                }
                            }
                            Err(Err(ClientError::Revoked { .. })) => {
                                active_pairing = None;
                                reconnect_scheduled_gen = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "This phone was removed. Pair it again to come back."
                                        .to_owned(),
                                });
                            }
                            Err(Err(err)) => {
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id: my_gen,
                                    reason: err.to_string(),
                                    return_to_pairing: true,
                                });
                            }
                            Err(Ok(reason)) => {
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id: my_gen,
                                    reason,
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
                        reconnect_scheduled_gen = None;
                        if !active_thread.is_empty() {
                            set_last_thread(&mut last_thread, &last_thread_tx, &active_thread);
                        }
                        teardown(
                            &mut active_conn,
                            &mut inbound_handle,
                            &mut route_handle,
                            &mut active_is_relay,
                            &active_reconcile_queued,
                        );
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
                        match connect_and_reconcile(&endpoint, &paired, keys, &last_thread).await {
                            ConnectReconcileOutcome::Ready {
                                conn,
                                rx,
                                is_relay,
                                snapshot,
                            } => {
                                let (status, board, cards) = *snapshot;
                                update_last_thread(&mut last_thread, &last_thread_tx, &board);
                                let mut route_rx = conn.subscribe_route();
                                let route_label =
                                    route_display_label(*route_rx.borrow_and_update(), is_relay)
                                        .to_owned();
                                let reconcile_queued = Arc::new(AtomicBool::new(false));
                                active_conn = Some(conn.clone());
                                active_is_relay = is_relay;
                                active_reconcile_queued = Arc::clone(&reconcile_queued);
                                inbound_handle = Some(spawn_inbound_forwarder(
                                    rx,
                                    my_gen,
                                    last_thread_rx.clone(),
                                    reconcile_queued,
                                    upd_tx.clone(),
                                    worker_cmd_tx.clone(),
                                ));
                                route_handle = Some(spawn_route_forwarder(
                                    route_rx,
                                    my_gen,
                                    is_relay,
                                    upd_tx.clone(),
                                ));
                                let _ = upd_tx.send(MobileUpdate::Reconciled {
                                    gen_id: my_gen,
                                    route_label,
                                    status,
                                    board,
                                    cards,
                                });
                            }
                            ConnectReconcileOutcome::Revoked => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                active_pairing = None;
                                reconnect_scheduled_gen = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "This phone was removed. Pair it again to come back."
                                        .to_owned(),
                                });
                            }
                            ConnectReconcileOutcome::Failed(reason) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                if active_pairing.is_some() {
                                    arm_auto_reconnect(
                                        &worker_cmd_tx,
                                        &mut gen_id,
                                        &mut reconnect_scheduled_gen,
                                        1,
                                    );
                                }
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id,
                                    reason,
                                    return_to_pairing: false,
                                });
                            }
                        }
                    }
                    MobileCmd::ConnectionClosed { gen_id: closed_gen } => {
                        if closed_gen != gen_id || active_conn.is_none() {
                            continue;
                        }
                        teardown(
                            &mut active_conn,
                            &mut inbound_handle,
                            &mut route_handle,
                            &mut active_is_relay,
                            &active_reconcile_queued,
                        );
                        if active_pairing.is_some() {
                            arm_auto_reconnect(
                                &worker_cmd_tx,
                                &mut gen_id,
                                &mut reconnect_scheduled_gen,
                                1,
                            );
                        }
                        let _ = upd_tx.send(MobileUpdate::Offline {
                            gen_id,
                            reason: "The connection closed.".to_owned(),
                            return_to_pairing: false,
                        });
                    }
                    MobileCmd::AutoReconnect {
                        gen_id: timer_gen,
                        attempt,
                    } => {
                        if timer_gen != gen_id || active_pairing.is_none() || active_conn.is_some()
                        {
                            continue;
                        }
                        reconnect_scheduled_gen = None;
                        let Some((keys, paired, loopback_override)) = active_pairing.clone() else {
                            continue;
                        };
                        let endpoint = match resolve_paired_endpoint(
                            loopback_override.as_deref(),
                            &paired,
                            allow_loopback_override,
                        ) {
                            Ok(ep) => ep,
                            Err(err) => {
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id: timer_gen,
                                    reason: err.to_string(),
                                    return_to_pairing: false,
                                });
                                continue;
                            }
                        };
                        match connect_and_reconcile(&endpoint, &paired, keys, &last_thread).await {
                            ConnectReconcileOutcome::Ready {
                                conn,
                                rx,
                                is_relay,
                                snapshot,
                            } => {
                                let (status, board, cards) = *snapshot;
                                update_last_thread(&mut last_thread, &last_thread_tx, &board);
                                let mut route_rx = conn.subscribe_route();
                                let route_label =
                                    route_display_label(*route_rx.borrow_and_update(), is_relay)
                                        .to_owned();
                                let reconcile_queued = Arc::new(AtomicBool::new(false));
                                active_conn = Some(conn.clone());
                                active_is_relay = is_relay;
                                active_reconcile_queued = Arc::clone(&reconcile_queued);
                                inbound_handle = Some(spawn_inbound_forwarder(
                                    rx,
                                    timer_gen,
                                    last_thread_rx.clone(),
                                    reconcile_queued,
                                    upd_tx.clone(),
                                    worker_cmd_tx.clone(),
                                ));
                                route_handle = Some(spawn_route_forwarder(
                                    route_rx,
                                    timer_gen,
                                    is_relay,
                                    upd_tx.clone(),
                                ));
                                let _ = upd_tx.send(MobileUpdate::Reconciled {
                                    gen_id: timer_gen,
                                    route_label,
                                    status,
                                    board,
                                    cards,
                                });
                            }
                            ConnectReconcileOutcome::Revoked => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                active_pairing = None;
                                reconnect_scheduled_gen = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: timer_gen,
                                    message: "This phone was removed. Pair it again to come back."
                                        .to_owned(),
                                });
                            }
                            ConnectReconcileOutcome::Failed(reason) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                arm_auto_reconnect(
                                    &worker_cmd_tx,
                                    &mut gen_id,
                                    &mut reconnect_scheduled_gen,
                                    attempt.saturating_add(1),
                                );
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id,
                                    reason,
                                    return_to_pairing: false,
                                });
                            }
                        }
                    }
                    MobileCmd::Reconcile {
                        active_thread,
                        from_gen,
                    } => {
                        if from_gen.is_some_and(|g| g != gen_id) {
                            continue;
                        }
                        if !active_thread.is_empty() {
                            set_last_thread(&mut last_thread, &last_thread_tx, &active_thread);
                        }
                        if !should_handle_reconcile(from_gen, gen_id, active_conn.is_some()) {
                            continue;
                        }
                        let Some(conn) = active_conn.clone() else {
                            continue;
                        };
                        if from_gen == Some(gen_id) {
                            active_reconcile_queued.store(false, Ordering::Release);
                        }
                        let my_gen = gen_id;
                        match run_reconcile(&conn, &last_thread).await {
                            Ok((status, board, cards)) => {
                                update_last_thread(&mut last_thread, &last_thread_tx, &board);
                                let route_label =
                                    route_display_label(conn.active_route(), active_is_relay)
                                        .to_owned();
                                let _ = upd_tx.send(MobileUpdate::Reconciled {
                                    gen_id: my_gen,
                                    route_label,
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
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                active_pairing = None;
                                reconnect_scheduled_gen = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "This phone was removed. Pair it again to come back."
                                        .to_owned(),
                                });
                            }
                            Err(Err(err)) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                if active_pairing.is_some() {
                                    arm_auto_reconnect(
                                        &worker_cmd_tx,
                                        &mut gen_id,
                                        &mut reconnect_scheduled_gen,
                                        1,
                                    );
                                }
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id,
                                    reason: err.to_string(),
                                    return_to_pairing: false,
                                });
                            }
                            Err(Ok(reason)) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                if active_pairing.is_some() {
                                    arm_auto_reconnect(
                                        &worker_cmd_tx,
                                        &mut gen_id,
                                        &mut reconnect_scheduled_gen,
                                        1,
                                    );
                                }
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id,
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
                            if active_pairing.is_some() {
                                arm_auto_reconnect(
                                    &worker_cmd_tx,
                                    &mut gen_id,
                                    &mut reconnect_scheduled_gen,
                                    1,
                                );
                            }
                            let _ = upd_tx.send(MobileUpdate::Offline {
                                gen_id,
                                reason: "The connection closed.".to_owned(),
                                return_to_pairing: false,
                            });
                            continue;
                        };
                        let my_gen = gen_id;
                        let params = json!({
                            "threadId": thread_id,
                            "requestKey": request_key,
                            "messageKey": message_key,
                            "text": text,
                        });
                        match tokio::time::timeout(
                            REMOTE_RPC_TIMEOUT,
                            conn.call("thread.send", params),
                        )
                        .await
                        {
                            Ok(Ok(val)) => {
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
                                        from_gen: Some(my_gen),
                                    });
                                } else {
                                    let reason = val
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("Your computer didn’t accept that.")
                                        .to_owned();
                                    let _ = upd_tx.send(MobileUpdate::Receipt {
                                        gen_id: my_gen,
                                        request_key,
                                        reply: Err(reason),
                                    });
                                }
                            }
                            Ok(Err(ClientError::Revoked { .. })) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                active_pairing = None;
                                reconnect_scheduled_gen = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "This phone was removed. Pair it again to come back."
                                        .to_owned(),
                                });
                            }
                            Ok(Err(err)) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                if active_pairing.is_some() {
                                    arm_auto_reconnect(
                                        &worker_cmd_tx,
                                        &mut gen_id,
                                        &mut reconnect_scheduled_gen,
                                        1,
                                    );
                                }
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id,
                                    reason: err.to_string(),
                                    return_to_pairing: false,
                                });
                            }
                            Err(_) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                if active_pairing.is_some() {
                                    arm_auto_reconnect(
                                        &worker_cmd_tx,
                                        &mut gen_id,
                                        &mut reconnect_scheduled_gen,
                                        1,
                                    );
                                }
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id,
                                    reason: "Your computer took too long to answer.".to_owned(),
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
                                message: "The connection closed.".to_owned(),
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
                        match tokio::time::timeout(REMOTE_RPC_TIMEOUT, conn.call(method, params))
                            .await
                        {
                            Ok(Ok(val)) if val.get("ok").and_then(Value::as_bool) == Some(true) => {
                                let _ = worker_cmd_tx.send(MobileCmd::Reconcile {
                                    active_thread: last_thread.clone(),
                                    from_gen: Some(my_gen),
                                });
                            }
                            Ok(Ok(val)) => {
                                let msg = val
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Your computer didn’t accept that.")
                                    .to_owned();
                                let _ = upd_tx.send(MobileUpdate::ApprovalRefused {
                                    gen_id: my_gen,
                                    message: msg,
                                });
                            }
                            Ok(Err(ClientError::Revoked { .. })) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                active_pairing = None;
                                reconnect_scheduled_gen = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "This phone was removed. Pair it again to come back."
                                        .to_owned(),
                                });
                            }
                            Ok(Err(err)) => {
                                // Non-optimistic: do NOT auto-resend the approval RPC; only
                                // reconnect and reconcile.
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                if active_pairing.is_some() {
                                    arm_auto_reconnect(
                                        &worker_cmd_tx,
                                        &mut gen_id,
                                        &mut reconnect_scheduled_gen,
                                        1,
                                    );
                                }
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id,
                                    reason: err.to_string(),
                                    return_to_pairing: false,
                                });
                            }
                            Err(_) => {
                                // Non-optimistic: do NOT auto-resend the approval RPC; only
                                // reconnect and reconcile.
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                if active_pairing.is_some() {
                                    arm_auto_reconnect(
                                        &worker_cmd_tx,
                                        &mut gen_id,
                                        &mut reconnect_scheduled_gen,
                                        1,
                                    );
                                }
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id,
                                    reason: "Your computer took too long to answer.".to_owned(),
                                    return_to_pairing: false,
                                });
                            }
                        }
                    }
                    MobileCmd::CancelTurn { thread_id, turn_id } => {
                        let Some(conn) = active_conn.clone() else {
                            if active_pairing.is_some() {
                                arm_auto_reconnect(
                                    &worker_cmd_tx,
                                    &mut gen_id,
                                    &mut reconnect_scheduled_gen,
                                    1,
                                );
                            }
                            let _ = upd_tx.send(MobileUpdate::Offline {
                                gen_id,
                                reason: "The connection closed.".to_owned(),
                                return_to_pairing: false,
                            });
                            continue;
                        };
                        let my_gen = gen_id;
                        let params = json!({
                            "threadId": thread_id,
                            "turnId": turn_id,
                        });
                        match tokio::time::timeout(
                            REMOTE_RPC_TIMEOUT,
                            conn.call("thread.cancel", params),
                        )
                        .await
                        {
                            Ok(Ok(val)) if val.get("ok").and_then(Value::as_bool) == Some(true) => {
                                let _ = worker_cmd_tx.send(MobileCmd::Reconcile {
                                    active_thread: thread_id,
                                    from_gen: Some(my_gen),
                                });
                            }
                            Ok(Ok(_)) => {}
                            Ok(Err(ClientError::Revoked { .. })) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                active_pairing = None;
                                reconnect_scheduled_gen = None;
                                let _ = upd_tx.send(MobileUpdate::Revoked {
                                    gen_id: my_gen,
                                    message: "This phone was removed. Pair it again to come back."
                                        .to_owned(),
                                });
                            }
                            Ok(Err(err)) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                if active_pairing.is_some() {
                                    arm_auto_reconnect(
                                        &worker_cmd_tx,
                                        &mut gen_id,
                                        &mut reconnect_scheduled_gen,
                                        1,
                                    );
                                }
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id,
                                    reason: err.to_string(),
                                    return_to_pairing: false,
                                });
                            }
                            Err(_) => {
                                teardown(
                                    &mut active_conn,
                                    &mut inbound_handle,
                                    &mut route_handle,
                                    &mut active_is_relay,
                                    &active_reconcile_queued,
                                );
                                if active_pairing.is_some() {
                                    arm_auto_reconnect(
                                        &worker_cmd_tx,
                                        &mut gen_id,
                                        &mut reconnect_scheduled_gen,
                                        1,
                                    );
                                }
                                let _ = upd_tx.send(MobileUpdate::Offline {
                                    gen_id,
                                    reason: "Your computer took too long to answer.".to_owned(),
                                    return_to_pairing: false,
                                });
                            }
                        }
                    }
                    MobileCmd::Unpair => {
                        gen_id = gen_id.saturating_add(1);
                        reconnect_scheduled_gen = None;
                        teardown(
                            &mut active_conn,
                            &mut inbound_handle,
                            &mut route_handle,
                            &mut active_is_relay,
                            &active_reconcile_queued,
                        );
                        active_pairing = None;
                        set_last_thread(&mut last_thread, &last_thread_tx, "");
                    }
                }
            }
            teardown(
                &mut active_conn,
                &mut inbound_handle,
                &mut route_handle,
                &mut active_is_relay,
                &active_reconcile_queued,
            );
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
                    route_label,
                    status,
                    board,
                    cards,
                } => {
                    if gen_id < applied_gen {
                        continue;
                    }
                    applied_gen = gen_id;
                    store.update(|s| {
                        s.mobile_route_label = Some(SharedString::from(route_label));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_reconnect_backoff_is_bounded_exponential() {
        assert_eq!(mobile_reconnect_backoff_delay(0), Duration::from_secs(1));
        assert_eq!(mobile_reconnect_backoff_delay(1), Duration::from_secs(1));
        assert_eq!(mobile_reconnect_backoff_delay(2), Duration::from_secs(2));
        assert_eq!(mobile_reconnect_backoff_delay(3), Duration::from_secs(4));
        assert_eq!(mobile_reconnect_backoff_delay(4), Duration::from_secs(8));
        assert_eq!(mobile_reconnect_backoff_delay(5), Duration::from_secs(15));
        assert_eq!(mobile_reconnect_backoff_delay(99), Duration::from_secs(15));
    }

    #[test]
    fn apply_snapshot_projects_cancellable_and_prefers_approval_card_turn() {
        let mut state = BokiState::new_mobile_unpaired();
        let board = json!({
            "bots":[{"id":"analyst","name":"Desk analyst"}],
            "groups": [{
                "status": "working",
                "threads": [
                    {
                        "id": "thread-main",
                        "origin": "main",
                        "title": "Main",
                        "status": "working",
                        "approvals": []
                    },
                    {
                        "id": "thread-gated","botId":"analyst",
                        "origin": "owner",
                        "title": "Gated",
                        "status": "needs_you",
                        "approvals": [{
                            "approvalId": "appr-1",
                            "taskId": "attempt-1",
                            "summary": "tool"
                        }]
                    }
                ]
            }],
            "thread": {
                "threadId": "thread-main",
                "items": [],
                "cancellable": ["turn-live-1"]
            }
        });
        let cards = json!([{
            "taskId": "attempt-1",
            "turnId": "turn-card-9",
            "approvals": {
                "items": [{
                    "approvalId": "appr-1",
                    "status": "pending",
                    "summary": "tool"
                }]
            }
        },{"taskId":"attempt-2","turnId":"turn-other","approvals":{"items":[{"approvalId":"appr-1","status":"pending","summary":"different tool"}]}}]);

        apply_remote_snapshot_to_state(&mut state, &json!({}), &board, &cards);
        let approval = state.pending_approvals.values().next().unwrap();
        assert_eq!(state.speaker("thread-gated").as_ref(), "Desk analyst");
        assert_eq!(approval.actor.as_ref(), "@analyst");
        assert_eq!(approval.attempt_id.as_ref(), "attempt-1");
        let main_t = state
            .threads
            .iter()
            .find(|t| t.id.as_ref() == "thread-main")
            .expect("thread-main");
        assert_eq!(
            main_t.active_turn_id.as_ref().map(TurnId::as_str),
            Some("turn-live-1")
        );
        let gated_t = state
            .threads
            .iter()
            .find(|t| t.id.as_ref() == "thread-gated")
            .expect("thread-gated");
        assert_eq!(
            gated_t.active_turn_id.as_ref().map(TurnId::as_str),
            Some("turn-card-9")
        );

        let board_gated_viewed = json!({
            "groups": [{
                "status": "needs_you",
                "threads": [{
                    "id": "thread-gated","botId":"analyst",
                    "origin": "owner",
                    "title": "Gated",
                    "status": "needs_you",
                    "approvals": [{
                        "approvalId": "appr-1",
                        "taskId": "attempt-1",
                        "summary": "tool"
                    }]
                }]
            }],
            "thread": {
                "threadId": "thread-gated",
                "items": [],
                "cancellable": ["turn-fallback"]
            }
        });
        apply_remote_snapshot_to_state(&mut state, &json!({}), &board_gated_viewed, &cards);
        assert_eq!(
            state.threads[0].active_turn_id.as_ref().map(TurnId::as_str),
            Some("turn-card-9")
        );
    }

    #[tokio::test]
    async fn reconcile_guard_drops_stale_events_and_auto_reconnect_deduplicates() {
        assert!(!should_handle_reconcile(Some(1), 2, true));
        assert!(!should_handle_reconcile(Some(2), 2, false));
        assert!(!should_handle_reconcile(None, 2, false));
        assert!(should_handle_reconcile(Some(2), 2, true));
        assert!(should_handle_reconcile(None, 2, true));

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let mut gen_id = 3u64;
        let mut scheduled_gen = None;
        assert!(arm_auto_reconnect(
            &cmd_tx,
            &mut gen_id,
            &mut scheduled_gen,
            1
        ));
        assert_eq!(gen_id, 4);
        assert_eq!(scheduled_gen, Some(4));
        assert!(!arm_auto_reconnect(
            &cmd_tx,
            &mut gen_id,
            &mut scheduled_gen,
            1
        ));
        assert_eq!(gen_id, 4);
        assert!(cmd_rx.try_recv().is_err());

        // Clearing scheduled_gen allows the next backoff attempt to arm cleanly.
        scheduled_gen = None;
        assert!(arm_auto_reconnect(
            &cmd_tx,
            &mut gen_id,
            &mut scheduled_gen,
            2
        ));
        assert_eq!(gen_id, 5);
        assert_eq!(scheduled_gen, Some(5));
    }
}
