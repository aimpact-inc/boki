//! Standalone HTTP/1.1 + WebSocket relay server for `boki-relay`.
//!
//! All room state is ephemeral and kept in memory only: the relay never persists pairing payloads,
//! encrypted frames, or decryption keys to disk, and never links `direct_channel` cryptography.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use url::Url;
use uuid::Uuid;

use crate::now_unix_ms;
use crate::wake::{NoopWakeAdapter, PushWakeAdapter, PushWakeEvent, PushWakeReason};
use crate::wire::{ErrorBody, HealthResponse};
use byok_relay_wire::verify_host_hello;
use byok_relay_wire::{
    CLOSE_CODE_HOST_OFFLINE, CLOSE_CODE_HOST_RECONNECTED, CLOSE_CODE_RECONNECTED_SAME_INSTANCE,
    CLOSE_CODE_SUPERSEDED, CLOSE_CODE_UNAUTHORIZED_HOST, CLOSE_REASON_HOST_OFFLINE,
    CLOSE_REASON_HOST_RECONNECTED, CLOSE_REASON_RECONNECTED_SAME_INSTANCE, CLOSE_REASON_SUPERSEDED,
    CLOSE_REASON_UNAUTHORIZED_HOST, FrameKind, HOST_HELLO_TIMEOUT_SECS, HostHello,
    HostToRelayMessage, MAX_PAIR_BODY_BYTES, MAX_PHONES_PER_ROOM, PAIR_REQUEST_TIMEOUT_SECS,
    PushWakeTarget, RELAY_PROTOCOL_VERSION, RelayToHostMessage, decode_base64url, encode_base64url,
    validate_host_key_id, validate_wake_target,
};

const MAX_HTTP_HEAD_BYTES: usize = 16 * 1024;
const MAX_HOST_WS_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_PHONE_WS_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PENDING_PAIRS_PER_ROOM: usize = 64;
const HOST_CMD_CHANNEL_CAP: usize = 256;
const PHONE_CMD_CHANNEL_CAP: usize = 256;
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(10);
const SEC_WEBSOCKET_KEY_BYTES: usize = 16;

/// Cloneable handle that signals a running [`RelayServer`] to shut down gracefully.
#[derive(Clone, Debug)]
pub struct RelayShutdownHandle {
    tx: watch::Sender<bool>,
}

impl RelayShutdownHandle {
    /// Signals the accept loop and all active WebSocket sessions to terminate.
    pub fn shutdown(&self) {
        let _ = self.tx.send(true);
    }
}

/// Running in-process `boki-relay` server bound to a local [`SocketAddr`].
#[derive(Debug)]
pub struct RelayServer {
    local_addr: SocketAddr,
    shutdown: RelayShutdownHandle,
    task: JoinHandle<()>,
}

impl RelayServer {
    /// Binds a relay server with the keyless [`NoopWakeAdapter`].
    pub async fn bind(addr: SocketAddr) -> std::io::Result<Self> {
        Self::bind_with_wake(addr, Arc::new(NoopWakeAdapter)).await
    }

    /// Binds a relay server with a caller-supplied [`PushWakeAdapter`].
    pub async fn bind_with_wake(
        addr: SocketAddr,
        wake: Arc<dyn PushWakeAdapter>,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let state = Arc::new(RelayState {
            rooms: Mutex::new(HashMap::new()),
            next_conn_seq: AtomicU64::new(1),
            wake,
            shutdown_rx: shutdown_rx.clone(),
        });

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let conn_state = Arc::clone(&state);
                                tokio::spawn(async move {
                                    let _ = handle_connection(stream, conn_state).await;
                                });
                            }
                            Err(_) => {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            local_addr,
            shutdown: RelayShutdownHandle { tx: shutdown_tx },
            task,
        })
    }

    /// Returns the actual TCP address the server is listening on (useful when binding port `0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns a cloneable handle to trigger graceful shutdown from another task.
    pub fn shutdown_handle(&self) -> RelayShutdownHandle {
        self.shutdown.clone()
    }

    /// Triggers graceful shutdown and waits for the accept loop task to exit.
    pub async fn shutdown(self) {
        self.shutdown.shutdown();
        let _ = self.task.await;
    }

    /// Waits until the accept loop exits (triggered by [`RelayShutdownHandle::shutdown`]).
    pub async fn wait(self) {
        let _ = self.task.await;
    }
}

struct RelayState {
    rooms: Mutex<HashMap<String, Room>>,
    next_conn_seq: AtomicU64,
    wake: Arc<dyn PushWakeAdapter>,
    shutdown_rx: watch::Receiver<bool>,
}

#[derive(Default)]
struct Room {
    active_host: Option<ActiveHost>,
    wake_target: Option<PushWakeTarget>,
    pending_pairs: HashMap<String, oneshot::Sender<PairResponsePayload>>,
    phones: HashMap<String, PhoneHandle>,
}

struct ActiveHost {
    conn_seq: u64,
    instance_id: String,
    cmd_tx: mpsc::Sender<RelayToHostMessage>,
    // Dedicated close channel so 4000/4002 supersede closes preempt buffered frames.
    close_tx: Option<oneshot::Sender<(u16, &'static str)>>,
}

struct PhoneHandle {
    host_conn_seq: u64,
    cmd_tx: mpsc::Sender<PhoneCommand>,
    force_close_tx: Option<oneshot::Sender<(u16, String)>>,
}

struct PairResponsePayload {
    status: u16,
    retry_after_secs: Option<u64>,
    body: String,
}

enum PhoneCommand {
    SendText(String),
    SendBinary(Vec<u8>),
    Close { code: u16, reason: String },
}

enum Route<'a> {
    Healthz,
    HostWs(&'a str),
    Pair(&'a str),
    PhoneWs(&'a str),
}

fn lock_rooms(state: &RelayState) -> std::sync::MutexGuard<'_, HashMap<String, Room>> {
    state
        .rooms
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn parse_route(path: &str) -> Option<Route<'_>> {
    if path == "/healthz" {
        return Some(Route::Healthz);
    }
    let rest = path.strip_prefix("/relay/v1/room/")?;
    if let Some(id) = rest.strip_suffix("/host")
        && !id.is_empty()
        && !id.contains('/')
    {
        return Some(Route::HostWs(id));
    } else if let Some(id) = rest.strip_suffix("/remote/v1/pair")
        && !id.is_empty()
        && !id.contains('/')
    {
        return Some(Route::Pair(id));
    } else if let Some(id) = rest.strip_suffix("/remote/v1/ws")
        && !id.is_empty()
        && !id.contains('/')
    {
        return Some(Route::PhoneWs(id));
    }
    None
}

async fn handle_connection(stream: TcpStream, state: Arc<RelayState>) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::new(stream);
    let head = match tokio::time::timeout(
        HTTP_IO_TIMEOUT,
        read_http_head(&mut reader, MAX_HTTP_HEAD_BYTES),
    )
    .await
    {
        Ok(Ok(Some(head))) => head,
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(status)) => return write_error_json(reader.get_mut(), status, "bad_request").await,
        Err(_) => return write_error_json(reader.get_mut(), 408, "request_timeout").await,
    };

    let is_upgrade = is_upgrade_request(&head.headers);
    let pathname = match check_http_framing(&head, MAX_PAIR_BODY_BYTES, is_upgrade) {
        Ok(path) => path,
        Err(status) => {
            return write_error_json(reader.get_mut(), status, "invalid_request").await;
        }
    };

    let Some(route) = parse_route(&pathname) else {
        return write_error_json(reader.get_mut(), 404, "not_found").await;
    };

    match route {
        Route::Healthz => {
            if head.method != "GET" {
                return write_empty(reader.get_mut(), 405, &[("Allow", "GET")]).await;
            }
            if is_upgrade {
                return write_error_json(reader.get_mut(), 400, "unexpected_upgrade").await;
            }
            let body = serde_json::to_vec(&HealthResponse::ok()).unwrap_or_default();
            write_raw_response(reader.get_mut(), 200, "application/json", &[], &body).await
        }
        Route::HostWs(room_id) => {
            if head.method != "GET" {
                return write_empty(reader.get_mut(), 405, &[("Allow", "GET")]).await;
            }
            if validate_host_key_id(room_id).is_err() {
                return write_error_json(reader.get_mut(), 400, "invalid_host_key_id").await;
            }
            if !is_upgrade {
                return write_empty(reader.get_mut(), 426, &[("Upgrade", "websocket")]).await;
            }
            let Some(ws_key) = validate_ws_upgrade_headers(&head.headers) else {
                return write_error_json(reader.get_mut(), 400, "invalid_ws_upgrade").await;
            };
            let room_id = room_id.to_owned();
            let ws = upgrade_ws(reader, &ws_key, MAX_HOST_WS_MESSAGE_BYTES).await?;
            handle_host_ws(ws, room_id, state).await;
            Ok(())
        }
        Route::Pair(room_id) => {
            if head.method != "POST" {
                return write_empty(reader.get_mut(), 405, &[("Allow", "POST")]).await;
            }
            if is_upgrade {
                return write_error_json(reader.get_mut(), 400, "unexpected_upgrade").await;
            }
            if validate_host_key_id(room_id).is_err() {
                return write_error_json(reader.get_mut(), 400, "invalid_host_key_id").await;
            }
            handle_pair(reader, head, room_id.to_owned(), state).await
        }
        Route::PhoneWs(room_id) => {
            if head.method != "GET" {
                return write_empty(reader.get_mut(), 405, &[("Allow", "GET")]).await;
            }
            if validate_host_key_id(room_id).is_err() {
                return write_error_json(reader.get_mut(), 400, "invalid_host_key_id").await;
            }
            if !is_upgrade {
                return write_empty(reader.get_mut(), 426, &[("Upgrade", "websocket")]).await;
            }
            let Some(ws_key) = validate_ws_upgrade_headers(&head.headers) else {
                return write_error_json(reader.get_mut(), 400, "invalid_ws_upgrade").await;
            };
            handle_phone_ws(reader, &ws_key, room_id.to_owned(), state).await
        }
    }
}

async fn handle_host_ws(
    mut ws: WebSocketStream<TcpStream>,
    room_id: String,
    state: Arc<RelayState>,
) {
    let hello_result = tokio::time::timeout(
        Duration::from_secs(HOST_HELLO_TIMEOUT_SECS),
        read_first_host_text(&mut ws),
    )
    .await;

    let verified = match hello_result {
        Ok(Some(text)) => match serde_json::from_str::<HostHello>(&text) {
            Ok(hello) => match verify_host_hello(&hello, &room_id, now_unix_ms()) {
                Ok(verified) => verified,
                Err(_) => {
                    send_ws_close(
                        &mut ws,
                        CLOSE_CODE_UNAUTHORIZED_HOST,
                        CLOSE_REASON_UNAUTHORIZED_HOST,
                    )
                    .await;
                    return;
                }
            },
            Err(_) => {
                send_ws_close(
                    &mut ws,
                    CLOSE_CODE_UNAUTHORIZED_HOST,
                    CLOSE_REASON_UNAUTHORIZED_HOST,
                )
                .await;
                return;
            }
        },
        Ok(None) | Err(_) => {
            send_ws_close(
                &mut ws,
                CLOSE_CODE_UNAUTHORIZED_HOST,
                CLOSE_REASON_UNAUTHORIZED_HOST,
            )
            .await;
            return;
        }
    };

    let conn_seq = state.next_conn_seq.fetch_add(1, Ordering::Relaxed);
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<RelayToHostMessage>(HOST_CMD_CHANNEL_CAP);
    let (close_tx, mut close_rx) = oneshot::channel::<(u16, &'static str)>();

    let (superseded_previous, old_host_close, old_phones) = {
        let mut rooms = lock_rooms(&state);
        let room = rooms.entry(room_id.clone()).or_default();
        let old_host_close = room.active_host.take().and_then(|mut old| {
            let code = if old.instance_id != verified.instance_id {
                CLOSE_CODE_SUPERSEDED
            } else {
                CLOSE_CODE_RECONNECTED_SAME_INSTANCE
            };
            let reason = if old.instance_id != verified.instance_id {
                CLOSE_REASON_SUPERSEDED
            } else {
                CLOSE_REASON_RECONNECTED_SAME_INSTANCE
            };
            old.close_tx.take().map(|tx| (tx, code, reason))
        });
        let superseded = old_host_close.is_some();
        let old_phones: Vec<PhoneHandle> = room.phones.drain().map(|(_, handle)| handle).collect();
        // Drop pending pair waiters immediately so callers receive 503 instead of hanging 10s.
        room.pending_pairs.clear();
        room.active_host = Some(ActiveHost {
            conn_seq,
            instance_id: verified.instance_id,
            cmd_tx: cmd_tx.clone(),
            close_tx: Some(close_tx),
        });
        (superseded, old_host_close, old_phones)
    };

    if let Some((old_close_tx, code, reason)) = old_host_close {
        let _ = old_close_tx.send((code, reason));
    }
    for phone in old_phones {
        notify_phone_close(
            phone,
            CLOSE_CODE_HOST_RECONNECTED,
            CLOSE_REASON_HOST_RECONNECTED,
        );
    }

    let ready = RelayToHostMessage::HostReady {
        version: RELAY_PROTOCOL_VERSION,
        host_key_id: room_id.clone(),
        superseded_previous,
    };
    if send_relay_msg(&mut ws, &ready).await.is_err() {
        cleanup_host(&state, &room_id, conn_seq);
        return;
    }

    let mut shutdown_rx = state.shutdown_rx.clone();
    let mut close_rx_open = true;
    loop {
        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    send_ws_close(&mut ws, 1001, "server_shutdown").await;
                    break;
                }
            }
            forced = &mut close_rx, if close_rx_open => {
                match forced {
                    Ok((code, reason)) => {
                        send_ws_close(&mut ws, code, reason).await;
                        break;
                    }
                    Err(_) => {
                        close_rx_open = false;
                    }
                }
            }
            outgoing = cmd_rx.recv() => {
                match outgoing {
                    Some(msg) => {
                        if send_relay_msg(&mut ws, &msg).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(text))) => {
                        match serde_json::from_str::<HostToRelayMessage>(text.as_str()) {
                            Ok(msg) => {
                                handle_host_message(&state, &room_id, conn_seq, &cmd_tx, msg);
                            }
                            Err(_) => {
                                send_ws_close(&mut ws, 1002, "invalid_host_message").await;
                                break;
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(_))) | Some(Ok(WsMessage::Pong(_))) => {}
                    Some(Ok(WsMessage::Binary(_))) => {
                        send_ws_close(&mut ws, 1003, "unsupported_binary_frame").await;
                        break;
                    }
                    Some(Ok(WsMessage::Frame(_))) => {}
                    Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                }
            }
        }
    }

    cleanup_host(&state, &room_id, conn_seq);
}

async fn read_first_host_text(ws: &mut WebSocketStream<TcpStream>) -> Option<String> {
    loop {
        match ws.next().await? {
            Ok(WsMessage::Text(text)) => return Some(text.to_string()),
            Ok(WsMessage::Ping(_)) | Ok(WsMessage::Pong(_)) | Ok(WsMessage::Frame(_)) => continue,
            Ok(WsMessage::Binary(_)) | Ok(WsMessage::Close(_)) | Err(_) => return None,
        }
    }
}

fn handle_host_message(
    state: &RelayState,
    room_id: &str,
    conn_seq: u64,
    host_cmd_tx: &mpsc::Sender<RelayToHostMessage>,
    msg: HostToRelayMessage,
) {
    match msg {
        HostToRelayMessage::PairResponse {
            req_id,
            status,
            retry_after_secs,
            body,
        } => {
            let waiter = {
                let mut rooms = lock_rooms(state);
                rooms.get_mut(room_id).and_then(|room| {
                    if room.active_host.as_ref().map(|h| h.conn_seq) == Some(conn_seq) {
                        room.pending_pairs.remove(&req_id)
                    } else {
                        None
                    }
                })
            };
            if let Some(tx) = waiter {
                let _ = tx.send(PairResponsePayload {
                    status,
                    retry_after_secs,
                    body,
                });
            }
        }
        HostToRelayMessage::Frame {
            conn_id,
            kind,
            data,
        } => {
            let phone_tx = {
                let rooms = lock_rooms(state);
                rooms.get(room_id).and_then(|room| {
                    if room.active_host.as_ref().map(|h| h.conn_seq) == Some(conn_seq) {
                        room.phones.get(&conn_id).map(|p| p.cmd_tx.clone())
                    } else {
                        None
                    }
                })
            };
            let Some(phone_tx) = phone_tx else {
                return;
            };
            let cmd = match kind {
                FrameKind::Text => PhoneCommand::SendText(data),
                FrameKind::Binary => match decode_base64url(&data) {
                    Ok(bytes) => PhoneCommand::SendBinary(bytes),
                    Err(_) => {
                        let removed = remove_phone_if_host(state, room_id, &conn_id, conn_seq);
                        if let Some(handle) = removed {
                            notify_phone_close(handle, 1002, "invalid_binary_frame");
                        }
                        return;
                    }
                },
            };
            if let Err(mpsc::error::TrySendError::Full(_)) = phone_tx.try_send(cmd) {
                // Disconnect slow consumers rather than stalling other phones in the room.
                let removed = remove_phone_if_host(state, room_id, &conn_id, conn_seq);
                if let Some(handle) = removed {
                    notify_phone_close(handle, 1008, "slow_consumer");
                    let _ = host_cmd_tx.try_send(RelayToHostMessage::PhoneClose {
                        conn_id,
                        code: 1008,
                        reason: "slow_consumer".to_owned(),
                    });
                }
            }
        }
        HostToRelayMessage::PhoneClose {
            conn_id,
            code,
            reason,
        } => {
            let removed = remove_phone_if_host(state, room_id, &conn_id, conn_seq);
            if let Some(handle) = removed {
                notify_phone_close(handle, sanitize_close_code(code), &reason);
            }
        }
        HostToRelayMessage::WakeRegister { target } => {
            let registered = {
                let mut rooms = lock_rooms(state);
                let room = rooms.entry(room_id.to_owned()).or_default();
                if room.active_host.as_ref().map(|h| h.conn_seq) != Some(conn_seq) {
                    return;
                }
                match target {
                    None => {
                        room.wake_target = None;
                        false
                    }
                    Some(t) => {
                        if validate_wake_target(&t).is_ok() {
                            room.wake_target = Some(t);
                            true
                        } else {
                            false
                        }
                    }
                }
            };
            let _ = host_cmd_tx.try_send(RelayToHostMessage::WakeAck { registered });
        }
        HostToRelayMessage::Ping { ts } => {
            let _ = host_cmd_tx.try_send(RelayToHostMessage::Pong { ts });
        }
        HostToRelayMessage::Pong { .. } => {}
    }
}

fn remove_phone_if_host(
    state: &RelayState,
    room_id: &str,
    conn_id: &str,
    host_conn_seq: u64,
) -> Option<PhoneHandle> {
    let mut rooms = lock_rooms(state);
    let room = rooms.get_mut(room_id)?;
    let matches_host = room
        .phones
        .get(conn_id)
        .is_some_and(|handle| handle.host_conn_seq == host_conn_seq);
    if matches_host {
        room.phones.remove(conn_id)
    } else {
        None
    }
}

fn cleanup_host(state: &RelayState, room_id: &str, conn_seq: u64) {
    let phones_to_close = {
        let mut rooms = lock_rooms(state);
        let Some(room) = rooms.get_mut(room_id) else {
            return;
        };
        if room.active_host.as_ref().map(|h| h.conn_seq) != Some(conn_seq) {
            return;
        }
        room.active_host = None;
        room.pending_pairs.clear();
        let phones: Vec<PhoneHandle> = room.phones.drain().map(|(_, handle)| handle).collect();
        if room.wake_target.is_none() {
            rooms.remove(room_id);
        }
        phones
    };
    for phone in phones_to_close {
        notify_phone_close(phone, CLOSE_CODE_HOST_OFFLINE, CLOSE_REASON_HOST_OFFLINE);
    }
}

fn notify_phone_close(mut phone: PhoneHandle, code: u16, reason: &str) {
    if phone
        .cmd_tx
        .try_send(PhoneCommand::Close {
            code,
            reason: reason.to_owned(),
        })
        .is_err()
        && let Some(tx) = phone.force_close_tx.take()
    {
        let _ = tx.send((code, reason.to_owned()));
    }
}

async fn handle_pair(
    mut reader: BufReader<TcpStream>,
    head: RawHttpRequest,
    room_id: String,
    state: Arc<RelayState>,
) -> std::io::Result<()> {
    let initial_check = {
        let rooms = lock_rooms(&state);
        match rooms.get(&room_id) {
            Some(room) if room.active_host.is_some() => Ok(()),
            Some(room) => Err(room.wake_target.clone()),
            None => Err(None),
        }
    };
    if let Err(wake_target) = initial_check {
        trigger_wake(&state, &room_id, PushWakeReason::PairRequest, wake_target).await;
        return write_error_json(reader.get_mut(), 503, CLOSE_REASON_HOST_OFFLINE).await;
    }

    let raw_body = match tokio::time::timeout(
        HTTP_IO_TIMEOUT,
        read_bounded_body(&mut reader, &head.headers, MAX_PAIR_BODY_BYTES),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(status)) => {
            return write_error_json(reader.get_mut(), status, "invalid_body").await;
        }
        Err(_) => return write_error_json(reader.get_mut(), 408, "request_timeout").await,
    };
    let body = match String::from_utf8(raw_body) {
        Ok(text) => text,
        Err(_) => return write_error_json(reader.get_mut(), 400, "invalid_utf8_body").await,
    };

    enum PairRegisterOutcome {
        Registered(mpsc::Sender<RelayToHostMessage>),
        Offline(Option<PushWakeTarget>),
        TooManyPending,
    }

    let req_id = Uuid::new_v4().to_string();
    let (resp_tx, resp_rx) = oneshot::channel::<PairResponsePayload>();
    let register_outcome = {
        let mut rooms = lock_rooms(&state);
        match rooms.get_mut(&room_id) {
            None => PairRegisterOutcome::Offline(None),
            Some(room) => match room.active_host.as_ref() {
                None => PairRegisterOutcome::Offline(room.wake_target.clone()),
                Some(host) => {
                    if room.pending_pairs.len() >= MAX_PENDING_PAIRS_PER_ROOM {
                        PairRegisterOutcome::TooManyPending
                    } else {
                        let host_tx = host.cmd_tx.clone();
                        room.pending_pairs.insert(req_id.clone(), resp_tx);
                        PairRegisterOutcome::Registered(host_tx)
                    }
                }
            },
        }
    };
    let registered = match register_outcome {
        PairRegisterOutcome::Registered(host_tx) => host_tx,
        PairRegisterOutcome::Offline(wake_target) => {
            trigger_wake(&state, &room_id, PushWakeReason::PairRequest, wake_target).await;
            return write_error_json(reader.get_mut(), 503, CLOSE_REASON_HOST_OFFLINE).await;
        }
        PairRegisterOutcome::TooManyPending => {
            return write_error_json(reader.get_mut(), 429, "too_many_pending_pairs").await;
        }
    };

    if registered
        .try_send(RelayToHostMessage::PairRequest {
            req_id: req_id.clone(),
            body,
        })
        .is_err()
    {
        {
            let mut rooms = lock_rooms(&state);
            if let Some(room) = rooms.get_mut(&room_id) {
                room.pending_pairs.remove(&req_id);
            }
        }
        return write_error_json(reader.get_mut(), 503, CLOSE_REASON_HOST_OFFLINE).await;
    }

    let response =
        match tokio::time::timeout(Duration::from_secs(PAIR_REQUEST_TIMEOUT_SECS), resp_rx).await {
            Ok(Ok(payload)) => payload,
            Ok(Err(_)) => {
                return write_error_json(reader.get_mut(), 503, CLOSE_REASON_HOST_OFFLINE).await;
            }
            Err(_) => {
                {
                    let mut rooms = lock_rooms(&state);
                    if let Some(room) = rooms.get_mut(&room_id) {
                        room.pending_pairs.remove(&req_id);
                    }
                }
                return write_error_json(reader.get_mut(), 504, "host_timeout").await;
            }
        };

    if !(200..=599).contains(&response.status) {
        return write_error_json(reader.get_mut(), 502, "invalid_host_response").await;
    }

    let retry_header = response.retry_after_secs.map(|s| s.to_string());
    let extra_headers: Vec<(&str, &str)> = match retry_header.as_deref() {
        Some(secs) => vec![("Retry-After", secs)],
        None => Vec::new(),
    };
    write_raw_response(
        reader.get_mut(),
        response.status,
        "application/json",
        &extra_headers,
        response.body.as_bytes(),
    )
    .await
}

async fn handle_phone_ws(
    mut reader: BufReader<TcpStream>,
    ws_key: &str,
    room_id: String,
    state: Arc<RelayState>,
) -> std::io::Result<()> {
    let conn_id = Uuid::new_v4().to_string();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<PhoneCommand>(PHONE_CMD_CHANNEL_CAP);
    let (force_close_tx, mut force_close_rx) = oneshot::channel::<(u16, String)>();

    enum AdmitOutcome {
        Admitted {
            host_conn_seq: u64,
            host_cmd_tx: mpsc::Sender<RelayToHostMessage>,
        },
        Offline(Option<PushWakeTarget>),
        Full,
    }

    let outcome = {
        let mut rooms = lock_rooms(&state);
        match rooms.get_mut(&room_id) {
            None => AdmitOutcome::Offline(None),
            Some(room) => match room.active_host.as_ref() {
                None => AdmitOutcome::Offline(room.wake_target.clone()),
                Some(_) if room.phones.len() >= MAX_PHONES_PER_ROOM => AdmitOutcome::Full,
                Some(host) => {
                    if host
                        .cmd_tx
                        .try_send(RelayToHostMessage::PhoneOpen {
                            conn_id: conn_id.clone(),
                        })
                        .is_ok()
                    {
                        let host_conn_seq = host.conn_seq;
                        let host_cmd_tx = host.cmd_tx.clone();
                        room.phones.insert(
                            conn_id.clone(),
                            PhoneHandle {
                                host_conn_seq,
                                cmd_tx,
                                force_close_tx: Some(force_close_tx),
                            },
                        );
                        AdmitOutcome::Admitted {
                            host_conn_seq,
                            host_cmd_tx,
                        }
                    } else {
                        AdmitOutcome::Offline(room.wake_target.clone())
                    }
                }
            },
        }
    };

    let (host_conn_seq, host_cmd_tx) = match outcome {
        AdmitOutcome::Admitted {
            host_conn_seq,
            host_cmd_tx,
        } => (host_conn_seq, host_cmd_tx),
        AdmitOutcome::Offline(wake_target) => {
            return write_offline_phone_ws(reader.get_mut(), &state, &room_id, wake_target).await;
        }
        AdmitOutcome::Full => {
            return write_error_json(reader.get_mut(), 429, "room_full").await;
        }
    };

    let mut ws = upgrade_ws(reader, ws_key, MAX_PHONE_WS_MESSAGE_BYTES).await?;
    let mut shutdown_rx = state.shutdown_rx.clone();
    let mut force_close_open = true;
    let mut close_code: u16 = 1006;
    let mut close_reason = "connection_closed".to_owned();

    loop {
        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    send_ws_close(&mut ws, 1001, "server_shutdown").await;
                    break;
                }
            }
            forced = &mut force_close_rx, if force_close_open => {
                match forced {
                    Ok((code, reason)) => {
                        send_ws_close(&mut ws, sanitize_close_code(code), &reason).await;
                        break;
                    }
                    Err(_) => {
                        force_close_open = false;
                    }
                }
            }
            outgoing = cmd_rx.recv() => {
                match outgoing {
                    Some(PhoneCommand::SendText(text)) => {
                        if ws.send(WsMessage::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(PhoneCommand::SendBinary(bytes)) => {
                        if ws.send(WsMessage::Binary(bytes.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(PhoneCommand::Close { code, reason }) => {
                        send_ws_close(&mut ws, sanitize_close_code(code), &reason).await;
                        break;
                    }
                    None => break,
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(text))) => {
                        let frame = RelayToHostMessage::Frame {
                            conn_id: conn_id.clone(),
                            kind: FrameKind::Text,
                            data: text.to_string(),
                        };
                        if host_cmd_tx.send(frame).await.is_err() {
                            send_ws_close(&mut ws, CLOSE_CODE_HOST_OFFLINE, CLOSE_REASON_HOST_OFFLINE).await;
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        let frame = RelayToHostMessage::Frame {
                            conn_id: conn_id.clone(),
                            kind: FrameKind::Binary,
                            data: encode_base64url(&bytes),
                        };
                        if host_cmd_tx.send(frame).await.is_err() {
                            send_ws_close(&mut ws, CLOSE_CODE_HOST_OFFLINE, CLOSE_REASON_HOST_OFFLINE).await;
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Ping(_))) | Some(Ok(WsMessage::Pong(_))) | Some(Ok(WsMessage::Frame(_))) => {}
                    Some(Ok(WsMessage::Close(frame))) => {
                        if let Some(frame) = frame {
                            close_code = u16::from(frame.code);
                            close_reason = frame.reason.to_string();
                        } else {
                            close_code = 1000;
                            close_reason.clear();
                        }
                        break;
                    }
                    Some(Err(_)) | None => break,
                }
            }
        }
    }

    // Only emit phone_close to the Host if this phone was still registered under the same Host
    // connection (so Host-initiated close and supersede never emit duplicate/stale phone_close).
    if remove_phone_if_host(&state, &room_id, &conn_id, host_conn_seq).is_some() {
        let _ = host_cmd_tx
            .send(RelayToHostMessage::PhoneClose {
                conn_id,
                code: close_code,
                reason: close_reason,
            })
            .await;
    }

    Ok(())
}

async fn write_offline_phone_ws(
    stream: &mut TcpStream,
    state: &RelayState,
    room_id: &str,
    wake_target: Option<PushWakeTarget>,
) -> std::io::Result<()> {
    trigger_wake(state, room_id, PushWakeReason::PhoneWs, wake_target).await;
    write_error_json(stream, 503, CLOSE_REASON_HOST_OFFLINE).await
}

async fn trigger_wake(
    state: &RelayState,
    room_id: &str,
    reason: PushWakeReason,
    wake_target: Option<PushWakeTarget>,
) {
    let Some(target) = wake_target else {
        return;
    };
    let event = PushWakeEvent {
        host_key_id: room_id.to_owned(),
        reason,
        target,
        timestamp_ms: now_unix_ms(),
    };
    let _ = state.wake.wake(event).await;
}

async fn send_relay_msg(
    ws: &mut WebSocketStream<TcpStream>,
    msg: &RelayToHostMessage,
) -> Result<(), tokio_tungstenite::tungstenite::Error> {
    let json = serde_json::to_string(msg).unwrap_or_default();
    ws.send(WsMessage::Text(json.into())).await
}

async fn send_ws_close(ws: &mut WebSocketStream<TcpStream>, code: u16, reason: &str) {
    let safe_code = sanitize_close_code(code);
    let _ = ws
        .send(WsMessage::Close(Some(CloseFrame {
            code: CloseCode::from(safe_code),
            reason: reason.into(),
        })))
        .await;
    let _ = ws.flush().await;
}

fn sanitize_close_code(code: u16) -> u16 {
    if matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999) {
        code
    } else {
        1000
    }
}

async fn upgrade_ws(
    mut reader: BufReader<TcpStream>,
    ws_key: &str,
    max_message_bytes: usize,
) -> std::io::Result<WebSocketStream<TcpStream>> {
    let accept = derive_accept_key(ws_key.as_bytes());
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\
         Cache-Control: no-store\r\n\r\n"
    );
    reader.get_mut().write_all(response.as_bytes()).await?;
    reader.get_mut().flush().await?;
    let stream = reader.into_inner();
    let mut ws_cfg = WebSocketConfig::default();
    ws_cfg.max_message_size = Some(max_message_bytes);
    ws_cfg.max_frame_size = Some(max_message_bytes);
    Ok(WebSocketStream::from_raw_socket(stream, Role::Server, Some(ws_cfg)).await)
}

async fn write_error_json(stream: &mut TcpStream, status: u16, error: &str) -> std::io::Result<()> {
    let body = serde_json::to_vec(&ErrorBody::new(error)).unwrap_or_default();
    write_raw_response(stream, status, "application/json", &[], &body).await
}

async fn write_empty(
    stream: &mut TcpStream,
    status: u16,
    extra_headers: &[(&str, &str)],
) -> std::io::Result<()> {
    write_raw_response(stream, status, "application/json", extra_headers, &[]).await
}

async fn write_raw_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let reason = status_reason(status);
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n",
        body.len()
    );
    for (name, value) in extra_headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        426 => "Upgrade Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

struct RawHttpRequest {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
}

fn check_http_framing(
    request: &RawHttpRequest,
    max_body_bytes: usize,
    is_upgrade: bool,
) -> Result<String, u16> {
    if request.version != "HTTP/1.1" && request.version != "HTTP/1.0" {
        return Err(400);
    }
    let raw_url = request.target.as_str();
    if raw_url.is_empty()
        || !raw_url.starts_with('/')
        || raw_url.starts_with("//")
        || raw_url.contains('\\')
        || raw_url.bytes().any(|b| b <= 0x1f || b == 0x7f)
    {
        return Err(400);
    }
    if raw_url.contains('#') || raw_url.contains('?') {
        return Err(404);
    }
    let lower = raw_url.to_ascii_lowercase();
    if lower.contains("%2f") || lower.contains("%5c") || lower.contains("%2e") {
        return Err(404);
    }
    let parsed = Url::parse(&format!("http://127.0.0.1{raw_url}")).map_err(|_| 400u16)?;
    if parsed.path() != raw_url || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(404);
    }

    let mut hosts = 0usize;
    let mut content_length_count = 0usize;
    let mut content_length_raw: Option<&str> = None;
    let mut has_transfer_encoding = false;

    for (name, value) in &request.headers {
        if name.is_empty() || name.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b':') {
            return Err(400);
        }
        if value.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f) {
            return Err(400);
        }
        if name.eq_ignore_ascii_case("host") {
            hosts += 1;
            let trimmed = value.trim();
            if hosts != 1
                || trimmed.is_empty()
                || trimmed
                    .bytes()
                    .any(|b| b.is_ascii_whitespace() || b <= 0x1f || b == 0x7f)
            {
                return Err(400);
            }
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length_count += 1;
            content_length_raw = Some(value.trim());
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            has_transfer_encoding = true;
        }
    }

    if hosts != 1 {
        return Err(400);
    }
    if content_length_count > 1 || (content_length_count > 0 && has_transfer_encoding) {
        return Err(400);
    }

    let forbid_body = is_upgrade || request.method == "GET" || request.method == "HEAD";
    if let Some(raw_len) = content_length_raw {
        if !raw_len.bytes().all(|b| b.is_ascii_digit()) || raw_len.is_empty() {
            return Err(400);
        }
        let len: u64 = raw_len.parse().map_err(|_| 400u16)?;
        if forbid_body && len != 0 {
            return Err(400);
        }
        if len > max_body_bytes as u64 {
            return Err(413);
        }
    }
    if forbid_body && has_transfer_encoding {
        return Err(400);
    }

    Ok(raw_url.to_owned())
}

fn is_upgrade_request(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .any(|(name, value)| name.eq_ignore_ascii_case("upgrade") && !value.trim().is_empty())
}

fn validate_ws_upgrade_headers(headers: &[(String, String)]) -> Option<String> {
    let mut upgrade = None;
    let mut version = None;
    let mut key = None;
    let mut connection_tokens = Vec::new();
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("upgrade") {
            if upgrade.is_some() {
                return None;
            }
            upgrade = Some(value.trim().to_ascii_lowercase());
        } else if name.eq_ignore_ascii_case("connection") {
            for token in value.split(',') {
                connection_tokens.push(token.trim().to_ascii_lowercase());
            }
        } else if name.eq_ignore_ascii_case("sec-websocket-version") {
            if version.is_some() {
                return None;
            }
            version = Some(value.trim());
        } else if name.eq_ignore_ascii_case("sec-websocket-key") {
            if key.is_some() {
                return None;
            }
            key = Some(value.trim());
        }
    }
    if upgrade.as_deref() != Some("websocket") {
        return None;
    }
    if version != Some("13") {
        return None;
    }
    if !connection_tokens.iter().any(|t| t == "upgrade") {
        return None;
    }
    let trimmed_key = key?;
    let decoded = STANDARD.decode(trimmed_key).ok()?;
    if decoded.len() != SEC_WEBSOCKET_KEY_BYTES || STANDARD.encode(&decoded) != trimmed_key {
        return None;
    }
    Some(trimmed_key.to_owned())
}

async fn read_http_head<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    max_head_bytes: usize,
) -> Result<Option<RawHttpRequest>, u16> {
    let mut total = 0usize;
    let mut line = String::new();
    let n = read_bounded_line(reader, &mut line, max_head_bytes, &mut total).await?;
    if n == 0 {
        return Ok(None);
    }
    let req_line = line
        .strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .ok_or(400u16)?;
    let mut parts = req_line.split(' ');
    let method = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(400u16)?
        .to_owned();
    let target = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(400u16)?
        .to_owned();
    let version = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(400u16)?
        .to_owned();
    if parts.next().is_some() {
        return Err(400);
    }
    if !method.bytes().all(|b| b.is_ascii_uppercase() || b == b'-') {
        return Err(400);
    }

    let mut headers = Vec::new();
    loop {
        line.clear();
        let n = read_bounded_line(reader, &mut line, max_head_bytes, &mut total).await?;
        if n == 0 {
            return Err(400);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        let header_line = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .ok_or(400u16)?;
        let (raw_name, raw_value) = header_line.split_once(':').ok_or(400u16)?;
        if raw_name.is_empty() || raw_name.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(400);
        }
        headers.push((
            raw_name.to_ascii_lowercase(),
            raw_value.trim_matches(|c| c == ' ' || c == '\t').to_owned(),
        ));
    }

    Ok(Some(RawHttpRequest {
        method,
        target,
        version,
        headers,
    }))
}

async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    buf: &mut String,
    max_total: usize,
    total: &mut usize,
) -> Result<usize, u16> {
    let mut raw = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(|_| 400u16)?;
        if available.is_empty() {
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            *total = total.checked_add(take).ok_or(431u16)?;
            if *total > max_total {
                return Err(431);
            }
            raw.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let take = available.len();
        *total = total.checked_add(take).ok_or(431u16)?;
        if *total > max_total {
            return Err(431);
        }
        raw.extend_from_slice(available);
        reader.consume(take);
    }
    if raw.is_empty() {
        return Ok(0);
    }
    let text = String::from_utf8(raw).map_err(|_| 400u16)?;
    let len = text.len();
    buf.push_str(&text);
    Ok(len)
}

async fn read_bounded_body<R: AsyncReadExt + Unpin>(
    reader: &mut BufReader<R>,
    headers: &[(String, String)],
    max_body_bytes: usize,
) -> Result<Vec<u8>, u16> {
    let mut transfer_encoding: Option<&str> = None;
    let mut content_length: Option<usize> = None;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("transfer-encoding") {
            if transfer_encoding.is_some() {
                return Err(400);
            }
            transfer_encoding = Some(value.trim());
        } else if name.eq_ignore_ascii_case("content-length") {
            let len: u64 = value.trim().parse().map_err(|_| 400u16)?;
            if len > max_body_bytes as u64 {
                return Err(413);
            }
            content_length = Some(usize::try_from(len).map_err(|_| 413u16)?);
        }
    }

    if let Some(te) = transfer_encoding {
        if !te.eq_ignore_ascii_case("chunked") {
            return Err(400);
        }
        return read_chunked_body(reader, max_body_bytes).await;
    }

    let len = content_length.unwrap_or(0);
    let mut body = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut body).await.map_err(|_| 400u16)?;
    }
    Ok(body)
}

async fn read_chunked_body<R: AsyncBufReadExt + AsyncReadExt + Unpin>(
    reader: &mut R,
    max_body_bytes: usize,
) -> Result<Vec<u8>, u16> {
    let mut out = Vec::new();
    let mut line = String::new();
    let mut meta_bytes = 0usize;
    loop {
        line.clear();
        let n = read_bounded_line(reader, &mut line, 1024, &mut meta_bytes).await?;
        if n == 0 {
            return Err(400);
        }
        let size_str = line
            .strip_suffix("\r\n")
            .ok_or(400u16)?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16).map_err(|_| 400u16)?;
        if size == 0 {
            line.clear();
            let tail = read_bounded_line(reader, &mut line, 1024, &mut meta_bytes).await?;
            if tail == 0 || line != "\r\n" {
                return Err(400);
            }
            break;
        }
        let next_len = out.len().checked_add(size).ok_or(413u16)?;
        if next_len > max_body_bytes {
            return Err(413);
        }
        let start = out.len();
        out.resize(next_len, 0);
        reader
            .read_exact(&mut out[start..next_len])
            .await
            .map_err(|_| 400u16)?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).await.map_err(|_| 400u16)?;
        if crlf != *b"\r\n" {
            return Err(400);
        }
        meta_bytes = 0;
    }
    Ok(out)
}
