#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use boki_remote::{
    ActiveTransportRoute, ChunkReassembler, ClientError, DirectRoute, DualPriorityScheduler,
    HostHello, HostKeys, InMemoryPhoneStore, LanDirectConfig, ListenerConfig,
    MOBILE_REMOTE_PAIR_PATH, MOBILE_REMOTE_WS_PATH, MobileRemoteService, P256PrivateKey,
    PairedPhoneStore, PhoneConnectionOptions, PhoneId, PhoneInbound, PhoneRemoteMethod, Priority,
    QrPayload, RELAY_CLOSE_SUPERSEDED, RELAY_PROTOCOL_VERSION, Reassembled, RelayConfig,
    RelayConnectionState, RelayError, RelayWakeTarget, RemoteBridgeHandler, RemoteEndpoint,
    RemoteRpcResult, RouteKind, SCHEDULER_CHUNK_BYTES, SCHEDULER_WATERMARK_BYTES, SchedulerError,
    build_host_hello, classify_direct_ip, connect_managed, connect_managed_with_options,
    generate_phone_keypair, is_valid_instance_id, make_ping_frame, now_unix_ms, pair_with_host,
    parse_ping_frame, relay_room_urls, resolve_pairing_endpoint, split_utf8_chunks,
    verify_host_hello,
};
use futures_util::{SinkExt, StreamExt};
use p256::elliptic_curve::rand_core::{TryCryptoRng, TryRng};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role};
use uuid::Uuid;

struct TestRng;

impl TryRng for TestRng {
    type Error = core::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut b = [0u8; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut b = [0u8; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Self::Error> {
        getrandom::fill(dest).unwrap();
        Ok(())
    }
}

impl TryCryptoRng for TestRng {}

fn new_host_pair() -> (P256PrivateKey, Arc<HostKeys>) {
    let mut rng = TestRng;
    let sign = P256PrivateKey::generate(&mut rng);
    let kem = P256PrivateKey::generate(&mut rng);
    let keys = Arc::new(HostKeys::new(sign.clone(), kem).unwrap());
    (sign, keys)
}

#[derive(Default)]
struct TestBridge {
    large_report: bool,
    status_gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
}

impl RemoteBridgeHandler for TestBridge {
    fn call<'a>(
        &'a self,
        _phone_id: &'a PhoneId,
        method: PhoneRemoteMethod,
        _params: Value,
    ) -> Pin<Box<dyn Future<Output = RemoteRpcResult> + Send + 'a>> {
        let large_report = self.large_report;
        let gate = if method == PhoneRemoteMethod::Status {
            self.status_gate.lock().take()
        } else {
            None
        };
        Box::pin(async move {
            if let Some((entered, release)) = gate {
                entered.notify_one();
                release.notified().await;
            }
            match method {
                PhoneRemoteMethod::Status => Ok(json!({
                    "state": "running",
                    "pid": 1234,
                    "activeWork": 1,
                })),
                PhoneRemoteMethod::ThreadReport if large_report => {
                    let items: Vec<Value> = (0..600)
                        .map(|i| json!({ "ref": format!("b-{i:04}-{}", "x".repeat(40)) }))
                        .collect();
                    Ok(json!({
                        "rev": 7,
                        "summary": {
                            "blockCount": 600,
                            "readyBlockCount": 600,
                            "degradedBlockCount": 0,
                            "asOf": "2026-12-25T10:00:00Z",
                        },
                        "items": items,
                    }))
                }
                PhoneRemoteMethod::BoardView
                | PhoneRemoteMethod::ThreadReport
                | PhoneRemoteMethod::ThreadMarkViewed
                | PhoneRemoteMethod::ActivityCards
                | PhoneRemoteMethod::ActivityCard
                | PhoneRemoteMethod::ThreadOpen
                | PhoneRemoteMethod::ThreadSend
                | PhoneRemoteMethod::ThreadCancel
                | PhoneRemoteMethod::ThreadDecideCard
                | PhoneRemoteMethod::ActivityApprove
                | PhoneRemoteMethod::ActivityReject
                | PhoneRemoteMethod::ThreadAct => Ok(json!({ "ok": true })),
            }
        })
    }
}

#[tokio::test]
async fn scheduler_preempts_64kib_low_priority_on_32kib_per_sec_stream_under_450ms() {
    // Verify 16 KiB watermark gate directly first.
    let mut gate_sched =
        DualPriorityScheduler::new(SCHEDULER_CHUNK_BYTES, SCHEDULER_WATERMARK_BYTES);
    let large_utf8 = json!({
        "kind": "rpc_result",
        "id": 99,
        "result": {
            "text": "こんにちは🌍".repeat(6200),
        }
    });
    let large_bytes = serde_json::to_vec(&large_utf8).unwrap();
    assert!(large_bytes.len() > 64 * 1024);

    assert_eq!(
        gate_sched.enqueue_auto(large_bytes.clone()).unwrap(),
        Priority::Low
    );
    assert!(gate_sched.pop_next(SCHEDULER_WATERMARK_BYTES).is_none());
    let ping = make_ping_frame(1_798_190_000_000);
    gate_sched.enqueue_control(&ping).unwrap();
    let (prio, frame) = gate_sched
        .pop_next(SCHEDULER_WATERMARK_BYTES)
        .expect("high-priority ping bypasses low-priority watermark");
    assert_eq!(prio, Priority::High);
    assert_eq!(
        parse_ping_frame(&serde_json::from_slice(&frame).unwrap()),
        Some(1_798_190_000_000)
    );

    // Confirm every chunk is <= 8 KiB and valid UTF-8.
    let chunks = split_utf8_chunks("msg-utf8", &large_bytes, SCHEDULER_CHUNK_BYTES).unwrap();
    assert!(chunks.len() > 8);
    for chunk in &chunks {
        assert!(chunk.len() <= SCHEDULER_CHUNK_BYTES);
        assert!(std::str::from_utf8(chunk).is_ok());
    }

    // Deterministic 32 KiB/s throttled stream simulation.
    let scheduler = Arc::new(Mutex::new(DualPriorityScheduler::default()));
    scheduler.lock().enqueue_auto(large_bytes.clone()).unwrap();

    let (wire_tx, mut wire_rx) = mpsc::unbounded_channel::<(Priority, Vec<u8>, Instant)>();
    let sender_sched = Arc::clone(&scheduler);
    let start = Instant::now();
    let writer = tokio::spawn(async move {
        let bytes_per_sec = 32.0 * 1024.0;
        loop {
            let next = sender_sched.lock().pop_next(0);
            let Some((prio, bytes)) = next else {
                break;
            };
            let tx_duration = Duration::from_secs_f64(bytes.len() as f64 / bytes_per_sec);
            tokio::time::sleep(tx_duration).await;
            wire_tx.send((prio, bytes, Instant::now())).unwrap();
        }
    });

    // Enqueue a high-priority ping while chunk 0 (~250 ms) is in flight.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let ping_enqueued_at = Instant::now();
    scheduler.lock().enqueue_control(&ping).unwrap();

    let mut reassembler = ChunkReassembler::default();
    let mut seq = Vec::new();
    let mut ping_latency = None;
    let mut reassembled_large = None;

    while let Some((prio, bytes, arrived_at)) = wire_rx.recv().await {
        seq.push(prio);
        match reassembler.feed_bytes(&bytes).unwrap() {
            Reassembled::Pending => {}
            Reassembled::Complete(val) => {
                if parse_ping_frame(&val) == Some(1_798_190_000_000) {
                    ping_latency = Some(arrived_at.duration_since(ping_enqueued_at));
                } else {
                    reassembled_large = Some(val);
                }
            }
        }
    }
    writer.await.unwrap();

    assert_eq!(seq[0], Priority::Low, "chunk 0 was already in flight");
    assert_eq!(
        seq[1],
        Priority::High,
        "high-priority ping MUST preempt immediately after chunk 0"
    );
    let latency = ping_latency.expect("ping arrived");
    assert!(
        latency < Duration::from_millis(450),
        "expected ping latency < 450ms at 32 KiB/s, got {latency:?} (total {:?})",
        start.elapsed()
    );
    assert_eq!(reassembled_large.unwrap(), large_utf8);
}

#[test]
fn chunk_reassembler_enforces_limits_and_allows_unchunked_frames() {
    let mut r = ChunkReassembler::new(1024, 8);
    let plain = json!({ "kind": "event", "seq": 1 });
    assert_eq!(
        r.feed_bytes(&serde_json::to_vec(&plain).unwrap()).unwrap(),
        Reassembled::Complete(plain)
    );

    // Out-of-order reassembly.
    let c1 = json!({ "__bokiChunk": 1, "msgId": "ooo", "index": 1, "total": 2, "part": "\"ok\"}" });
    let c0 = json!({ "__bokiChunk": 1, "msgId": "ooo", "index": 0, "total": 2, "part": "{\"a\":" });
    assert_eq!(r.feed_value(c1).unwrap(), Reassembled::Pending);
    assert_eq!(
        r.feed_value(c0).unwrap(),
        Reassembled::Complete(json!({ "a": "ok" }))
    );
    assert_eq!(r.buffered_bytes(), 0);
    assert_eq!(r.active_messages(), 0);

    // Max 8 concurrent incomplete messages.
    for i in 0..8 {
        let chunk = json!({ "__bokiChunk": 1, "msgId": format!("m{i}"), "index": 0, "total": 2, "part": "x" });
        assert_eq!(r.feed_value(chunk).unwrap(), Reassembled::Pending);
    }
    let ninth = json!({ "__bokiChunk": 1, "msgId": "m8", "index": 0, "total": 2, "part": "x" });
    assert_eq!(
        r.feed_value(ninth),
        Err(SchedulerError::TooManyConcurrentChunks)
    );

    // Duplicate chunk index fails closed.
    let dup = json!({ "__bokiChunk": 1, "msgId": "m0", "index": 0, "total": 2, "part": "y" });
    assert!(matches!(
        r.feed_value(dup),
        Err(SchedulerError::MalformedChunk(_))
    ));

    // Global byte cap enforced.
    let huge = json!({ "__bokiChunk": 1, "msgId": "m0", "index": 1, "total": 2, "part": "z".repeat(1025) });
    assert_eq!(r.feed_value(huge), Err(SchedulerError::PayloadTooLarge));
}

#[test]
fn relay_host_hello_auth_contract_and_url_resolution() {
    let (sign_key, host_keys) = new_host_pair();
    let host_key_id = host_keys.identity().id().to_string();
    assert_eq!(host_key_id.len(), 43);
    assert!(!host_key_id.contains('='));

    let now = 1_798_190_000_000u64;
    let hello = build_host_hello(&host_keys, &sign_key, "desk-instance-1", now).unwrap();
    assert_eq!(hello.msg_type, "host_hello");
    assert_eq!(hello.version, RELAY_PROTOCOL_VERSION);
    assert!(!hello.host_sign_public_key.contains('='));
    assert!(!hello.host_kem_public_key.contains('='));
    assert!(!hello.signature.contains('='));
    assert_eq!(
        URL_SAFE_NO_PAD
            .decode(&hello.host_sign_public_key)
            .unwrap()
            .len(),
        65
    );
    assert_eq!(
        URL_SAFE_NO_PAD
            .decode(&hello.host_kem_public_key)
            .unwrap()
            .len(),
        65
    );
    assert_eq!(URL_SAFE_NO_PAD.decode(&hello.signature).unwrap().len(), 64);

    assert_eq!(
        verify_host_hello(&hello, &host_key_id, now + 300_000),
        Ok(())
    );
    assert_eq!(
        verify_host_hello(&hello, &host_key_id, now + 300_001),
        Err(RelayError::ClockSkewExceeded)
    );
    assert_eq!(
        verify_host_hello(&hello, "wrong-host-id", now),
        Err(RelayError::InvalidAuth)
    );

    let mut tampered = hello.clone();
    tampered.instance_id = "other-instance".to_owned();
    assert_eq!(
        verify_host_hello(&tampered, &host_key_id, now),
        Err(RelayError::InvalidAuth)
    );

    assert!(!is_valid_instance_id(""));
    assert!(!is_valid_instance_id("has space"));
    assert!(!is_valid_instance_id(&"a".repeat(65)));
    assert!(is_valid_instance_id(&"a".repeat(64)));

    // Wrong signing key refused.
    let mut rng = TestRng;
    let other_sign = P256PrivateKey::generate(&mut rng);
    assert_eq!(
        build_host_hello(&host_keys, &other_sign, "inst-1", now),
        Err(RelayError::SigningKeyMismatch)
    );

    // Relay base URL checks.
    assert!(relay_room_urls("http://relay.example", &host_key_id, true).is_err());
    assert!(relay_room_urls("http://127.0.0.1:8787", &host_key_id, false).is_err());
    let (ws, http) = relay_room_urls("http://127.0.0.1:8787/", &host_key_id, true).unwrap();
    assert_eq!(
        ws,
        format!("ws://127.0.0.1:8787/relay/v1/room/{host_key_id}/host")
    );
    assert_eq!(
        http,
        format!("http://127.0.0.1:8787/relay/v1/room/{host_key_id}")
    );
    let (wss, https) = relay_room_urls("https://relay.example", &host_key_id, false).unwrap();
    assert_eq!(
        wss,
        format!("wss://relay.example/relay/v1/room/{host_key_id}/host")
    );
    assert_eq!(
        https,
        format!("https://relay.example/relay/v1/room/{host_key_id}")
    );

    // QR blank URL auto-use and loopback relay path matching.
    let secret = boki_remote::PairingSecret::from_bytes([9u8; 16]);
    let qr_url = format!("https://relay.example/relay/v1/room/{host_key_id}");
    let qr = QrPayload::new(&qr_url, host_keys.identity().clone(), secret).unwrap();
    assert_eq!(
        resolve_pairing_endpoint("", &qr, false).unwrap(),
        RemoteEndpoint::from_wss_url(&qr_url).unwrap()
    );
    assert_eq!(
        resolve_pairing_endpoint(
            &format!("http://127.0.0.1:8787/relay/v1/room/{host_key_id}"),
            &qr,
            true
        )
        .unwrap(),
        RemoteEndpoint::LoopbackRelay {
            port: 8787,
            room_path: format!("/relay/v1/room/{host_key_id}"),
        }
    );
    assert!(matches!(
        resolve_pairing_endpoint(
            &format!("http://127.0.0.1:8787/relay/v1/room/{host_key_id}"),
            &qr,
            false
        ),
        Err(ClientError::InvalidEndpoint(_))
    ));
    assert!(matches!(
        resolve_pairing_endpoint("http://127.0.0.1:8787/relay/v1/room/wrong", &qr, true),
        Err(ClientError::InvalidEndpoint(_))
    ));
    assert!(matches!(
        resolve_pairing_endpoint("http://192.168.1.5:8787/relay/v1/room/wrong", &qr, true),
        Err(ClientError::InvalidEndpoint(_))
    ));
}

// ---------------------------------------------------------------------------
// Minimal in-test mock Relay implementing Frozen P5 Relay Wire Contract v1
// ---------------------------------------------------------------------------

type PairWaiterMap = HashMap<String, oneshot::Sender<(u16, Option<u64>, String)>>;

struct MockRelayState {
    expected_host_key_id: String,
    host_tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
    host_connect_count: AtomicUsize,
    pair_waiters: Mutex<PairWaiterMap>,
    phones: Mutex<HashMap<String, mpsc::UnboundedSender<WsMessage>>>,
    observed_frames: Mutex<Vec<String>>,
    wake_registered: Mutex<Option<Value>>,
    superseded_ack: Arc<Notify>,
}

struct MockRelay {
    addr: SocketAddr,
    state: Arc<MockRelayState>,
    task: tokio::task::JoinHandle<()>,
}

impl MockRelay {
    async fn start(expected_host_key_id: String) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(MockRelayState {
            expected_host_key_id,
            host_tx: Mutex::new(None),
            host_connect_count: AtomicUsize::new(0),
            pair_waiters: Mutex::new(HashMap::new()),
            phones: Mutex::new(HashMap::new()),
            observed_frames: Mutex::new(Vec::new()),
            wake_registered: Mutex::new(None),
            superseded_ack: Arc::new(Notify::new()),
        });
        let loop_state = Arc::clone(&state);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let s = Arc::clone(&loop_state);
                tokio::spawn(async move {
                    let _ = handle_mock_relay_conn(stream, s).await;
                });
            }
        });
        Self { addr, state, task }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    fn close_host_with_code(&self, code: u16, reason: &str) {
        if let Some(tx) = self.state.host_tx.lock().take() {
            let _ = tx.send(format!("__CLOSE__:{code}:{reason}"));
        }
    }
}

impl Drop for MockRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle_mock_relay_conn(
    stream: TcpStream,
    state: Arc<MockRelayState>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).await? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = req_line.trim_end().split(' ').collect();
    if parts.len() < 3 {
        return Ok(());
    }
    let method = parts[0].to_owned();
    let path = parts[1].to_owned();
    let mut ws_key = None;
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.trim_end().split_once(':') {
            if k.eq_ignore_ascii_case("sec-websocket-key") {
                ws_key = Some(v.trim().to_owned());
            } else if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }

    let room_prefix = format!("/relay/v1/room/{}", state.expected_host_key_id);
    if method == "GET" && path == format!("{room_prefix}/host") {
        let key = ws_key.unwrap();
        let ws = upgrade_ws(reader.into_inner(), &key).await?;
        run_mock_host_ws(ws, state).await;
        return Ok(());
    }
    if method == "POST" && path == format!("{room_prefix}{MOBILE_REMOTE_PAIR_PATH}") {
        let mut body = vec![0u8; content_length];
        reader.read_exact(&mut body).await?;
        let raw_body = String::from_utf8(body).unwrap();
        let Some(host_tx) = state.host_tx.lock().clone() else {
            return write_http_json(reader.get_mut(), 503, None, r#"{"error":"host_offline"}"#)
                .await;
        };
        let req_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        state.pair_waiters.lock().insert(req_id.clone(), tx);
        let msg = json!({ "type": "pair_request", "reqId": req_id, "body": raw_body });
        let _ = host_tx.send(msg.to_string());
        let (status, retry_after, resp_body) = tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .unwrap()
            .unwrap();
        return write_http_json(reader.get_mut(), status, retry_after, &resp_body).await;
    }
    if method == "GET" && path == format!("{room_prefix}{MOBILE_REMOTE_WS_PATH}") {
        let key = ws_key.unwrap();
        let ws = upgrade_ws(reader.into_inner(), &key).await?;
        run_mock_phone_ws(ws, state).await;
        return Ok(());
    }
    write_http_json(reader.get_mut(), 404, None, r#"{"error":"not_found"}"#).await
}

async fn upgrade_ws(
    mut stream: TcpStream,
    key: &str,
) -> std::io::Result<WebSocketStream<TcpStream>> {
    let accept = derive_accept_key(key.as_bytes());
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await?;
    Ok(WebSocketStream::from_raw_socket(stream, Role::Server, None).await)
}

async fn write_http_json(
    stream: &mut TcpStream,
    status: u16,
    retry_after: Option<u64>,
    body: &str,
) -> std::io::Result<()> {
    let retry = retry_after
        .map(|s| format!("Retry-After: {s}\r\n"))
        .unwrap_or_default();
    let resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\n{retry}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

async fn run_mock_host_ws(ws: WebSocketStream<TcpStream>, state: Arc<MockRelayState>) {
    let (mut sink, mut stream) = ws.split();
    state.host_connect_count.fetch_add(1, Ordering::SeqCst);

    let Some(Ok(WsMessage::Text(hello_text))) = stream.next().await else {
        return;
    };
    let hello: HostHello = serde_json::from_str(hello_text.as_str()).unwrap();
    if verify_host_hello(&hello, &state.expected_host_key_id, now_unix_ms()).is_err() {
        let _ = sink
            .send(WsMessage::Close(Some(CloseFrame {
                code: CloseCode::Library(4001),
                reason: "unauthorized_host".into(),
            })))
            .await;
        return;
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let superseded_prev = state.host_tx.lock().replace(tx).is_some();
    let ready = json!({
        "type": "host_ready",
        "version": 1,
        "hostKeyId": state.expected_host_key_id,
        "supersededPrevious": superseded_prev,
    });
    sink.send(WsMessage::Text(ready.to_string().into()))
        .await
        .unwrap();

    loop {
        tokio::select! {
            Some(out) = rx.recv() => {
                if let Some(rest) = out.strip_prefix("__CLOSE__:") {
                    let (code_s, reason) = rest.split_once(':').unwrap();
                    let code: u16 = code_s.parse().unwrap();
                    let _ = sink.send(WsMessage::Close(Some(CloseFrame {
                        code: CloseCode::Library(code),
                        reason: reason.to_owned().into(),
                    }))).await;
                    let _ = sink.close().await;
                    state.superseded_ack.notify_one();
                    break;
                }
                if sink.send(WsMessage::Text(out.into())).await.is_err() {
                    break;
                }
            }
            msg = stream.next() => {
                let Some(Ok(WsMessage::Text(text))) = msg else {
                    break;
                };
                let val: Value = serde_json::from_str(text.as_str()).unwrap();
                match val["type"].as_str() {
                    Some("pair_response") => {
                        let req_id = val["reqId"].as_str().unwrap();
                        if let Some(waiter) = state.pair_waiters.lock().remove(req_id) {
                            let status = val["status"].as_u64().unwrap() as u16;
                            let retry = val["retryAfterSecs"].as_u64();
                            let body = val["body"].as_str().unwrap().to_owned();
                            let _ = waiter.send((status, retry, body));
                        }
                    }
                    Some("frame") => {
                        let conn_id = val["connId"].as_str().unwrap();
                        let kind = val["kind"].as_str().unwrap();
                        let data = val["data"].as_str().unwrap();
                        if kind == "binary" {
                            state.observed_frames.lock().push(data.to_owned());
                            let raw = URL_SAFE_NO_PAD.decode(data).unwrap();
                            if let Some(ptx) = state.phones.lock().get(conn_id).cloned() {
                                let _ = ptx.send(WsMessage::Binary(raw.into()));
                            }
                        } else if kind == "text"
                            && let Some(ptx) = state.phones.lock().get(conn_id).cloned()
                        {
                            let _ = ptx.send(WsMessage::Text(data.to_owned().into()));
                        }
                    }
                    Some("phone_close") => {
                        let conn_id = val["connId"].as_str().unwrap();
                        if let Some(ptx) = state.phones.lock().remove(conn_id) {
                            let code = val["code"].as_u64().unwrap_or(1000) as u16;
                            let reason = val["reason"].as_str().unwrap_or("").to_owned();
                            let _ = ptx.send(WsMessage::Close(Some(CloseFrame {
                                code: CloseCode::from(code),
                                reason: reason.into(),
                            })));
                        }
                    }
                    Some("wake_register") => {
                        *state.wake_registered.lock() = Some(val["target"].clone());
                        let ack = json!({ "type": "wake_ack", "registered": !val["target"].is_null() });
                        let _ = sink.send(WsMessage::Text(ack.to_string().into())).await;
                    }
                    Some("ping") => {
                        let pong = json!({ "type": "pong", "ts": val["ts"] });
                        let _ = sink.send(WsMessage::Text(pong.to_string().into())).await;
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn run_mock_phone_ws(ws: WebSocketStream<TcpStream>, state: Arc<MockRelayState>) {
    let Some(host_tx) = state.host_tx.lock().clone() else {
        return;
    };
    let conn_id = Uuid::new_v4().to_string();
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<WsMessage>();
    state.phones.lock().insert(conn_id.clone(), tx);

    let _ = host_tx.send(json!({ "type": "phone_open", "connId": conn_id }).to_string());

    loop {
        tokio::select! {
            Some(msg) = rx.recv() => {
                let is_close = matches!(msg, WsMessage::Close(_));
                if sink.send(msg).await.is_err() || is_close {
                    break;
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(text))) => {
                        let _ = host_tx.send(json!({
                            "type": "frame",
                            "connId": conn_id,
                            "kind": "text",
                            "data": text.as_str(),
                        }).to_string());
                    }
                    Some(Ok(WsMessage::Binary(bin))) => {
                        let encoded = URL_SAFE_NO_PAD.encode(&bin);
                        state.observed_frames.lock().push(encoded.clone());
                        let _ = host_tx.send(json!({
                            "type": "frame",
                            "connId": conn_id,
                            "kind": "binary",
                            "data": encoded,
                        }).to_string());
                    }
                    Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => {
                        let _ = host_tx.send(json!({
                            "type": "phone_close",
                            "connId": conn_id,
                            "code": 1000,
                            "reason": "client_closed",
                        }).to_string());
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    state.phones.lock().remove(&conn_id);
}

#[tokio::test]
async fn relay_pairing_rpc_events_revocation_and_opaque_wire() {
    let dir = tempfile::tempdir().unwrap();
    let (sign_key, host_keys) = new_host_pair();
    let host_key_id = host_keys.identity().id().to_string();
    let relay = MockRelay::start(host_key_id.clone()).await;

    let store = Arc::new(InMemoryPhoneStore::new());
    let bridge = Arc::new(TestBridge {
        large_report: true,
        status_gate: Mutex::new(None),
    });
    let svc = MobileRemoteService::new(
        dir.path(),
        Arc::clone(&host_keys),
        Arc::clone(&store) as Arc<dyn PairedPhoneStore>,
        Arc::clone(&bridge) as Arc<dyn RemoteBridgeHandler>,
        ListenerConfig::default(),
    )
    .unwrap();

    let mut cfg = RelayConfig::new(relay.base_url(), sign_key);
    cfg.allow_loopback_relay = true;
    cfg.wake_target = Some(RelayWakeTarget {
        provider: "noop".to_owned(),
        endpoint: "https://wake.invalid".to_owned(),
        opaque_token: "tok-opaque".to_owned(),
    });
    let mut state_rx = svc.enable_relay(cfg).await.unwrap();
    let room_url = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let RelayConnectionState::Connected { room_url } = state_rx.borrow().clone() {
                return room_url;
            }
            state_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(
        room_url,
        format!("{}/relay/v1/room/{host_key_id}", relay.base_url())
    );

    // Pair over Relay without binding any loopback listener on the Host.
    let pairing = svc
        .start_pairing(&format!(
            "https://relay.example/relay/v1/room/{host_key_id}"
        ))
        .unwrap();
    let qr = QrPayload::decode(&pairing.qr_uri).unwrap();
    let endpoint = resolve_pairing_endpoint(&room_url, &qr, true).unwrap();
    let (_phone_sk, phone_keys) = generate_phone_keypair();
    let paired = pair_with_host(&endpoint, &qr, &phone_keys, "Relay Phone", now_unix_ms())
        .await
        .unwrap();

    let (conn, mut rx) = connect_managed(&endpoint, &paired, Arc::clone(&phone_keys), true)
        .await
        .unwrap();
    let status = conn.call("status", json!({})).await.unwrap();
    assert_eq!(status["ok"], true);

    // Large > 8 KiB chunked RPC reply reassembles cleanly over Relay.
    let report = conn.call("thread.report", json!({})).await.unwrap();
    assert_eq!(report["ok"], true);
    let items = report["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 600);
    assert_eq!(
        items[599]["ref"].as_str().unwrap(),
        format!("b-0599-{}", "x".repeat(40))
    );

    // Ensure the Relay observed only opaque URL-safe base64 ciphertext with zero plaintext leakage.
    let seen = relay.state.observed_frames.lock().clone();
    assert!(!seen.is_empty());
    for frame in &seen {
        assert!(
            !frame.contains('='),
            "binary frames must use base64url-no-pad"
        );
        let raw = URL_SAFE_NO_PAD.decode(frame).unwrap();
        let lossy = String::from_utf8_lossy(&raw);
        assert!(!lossy.contains("thread.report"));
        assert!(!lossy.contains("b-0599-"));
    }

    // Push event flows over Relay.
    svc.event_sender()
        .send(json!({ "kind": "changed", "seq": 42 }));
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ev,
        PhoneInbound::Event(json!({ "kind": "changed", "seq": 42 }))
    );

    // Revocation propagates as a signed RevocationNotice through the Relay.
    svc.revoke_phone(&phone_keys.id().to_string())
        .await
        .unwrap();
    let revoked = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(revoked, PhoneInbound::Revoked { .. }));
    assert!(relay.state.wake_registered.lock().is_some());

    svc.disable_relay().await;
    assert_eq!(svc.relay_state(), RelayConnectionState::Disabled);
}

#[tokio::test]
async fn relay_4000_supersede_enters_standby_with_zero_auto_reconnect_until_resume() {
    let dir = tempfile::tempdir().unwrap();
    let (sign_key, host_keys) = new_host_pair();
    let relay = MockRelay::start(host_keys.identity().id().to_string()).await;

    let svc = MobileRemoteService::new(
        dir.path(),
        host_keys,
        Arc::new(InMemoryPhoneStore::new()),
        Arc::new(TestBridge::default()),
        ListenerConfig::default(),
    )
    .unwrap();

    let mut cfg = RelayConfig::new(relay.base_url(), sign_key);
    cfg.allow_loopback_relay = true;
    let mut state_rx = svc.enable_relay(cfg).await.unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        while !matches!(*state_rx.borrow(), RelayConnectionState::Connected { .. }) {
            state_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(relay.state.host_connect_count.load(Ordering::SeqCst), 1);

    // Close Host WS with `4000` (`superseded_by_newer_host`).
    relay.close_host_with_code(RELAY_CLOSE_SUPERSEDED, "superseded_by_newer_host");
    tokio::time::timeout(Duration::from_secs(2), async {
        while *state_rx.borrow() != RelayConnectionState::Superseded {
            state_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();

    // Standby must perform zero auto-reconnect attempts past the normal 200ms backoff window.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(relay.state.host_connect_count.load(Ordering::SeqCst), 1);
    assert_eq!(svc.relay_state(), RelayConnectionState::Superseded);

    // Explicit `resume_relay()` reconnects cleanly with a fresh HostHello.
    svc.resume_relay().unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !matches!(*state_rx.borrow(), RelayConnectionState::Connected { .. }) {
            state_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(relay.state.host_connect_count.load(Ordering::SeqCst), 2);

    svc.disable_relay().await;
}

#[tokio::test]
async fn lan_direct_and_tailnet_classification_ws_only_hot_swap_and_fallback() {
    // Exhaustive IP classification checks.
    assert_eq!(
        classify_direct_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))),
        Some(RouteKind::Tailnet)
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V4(Ipv4Addr::new(100, 127, 255, 254))),
        Some(RouteKind::Tailnet)
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V4(Ipv4Addr::new(100, 63, 255, 255))),
        None
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V4(Ipv4Addr::new(100, 128, 0, 0))),
        None
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))),
        Some(RouteKind::Lan)
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))),
        Some(RouteKind::Lan)
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1))),
        Some(RouteKind::Lan)
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V4(Ipv4Addr::new(172, 31, 255, 255))),
        Some(RouteKind::Lan)
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V4(Ipv4Addr::new(172, 32, 0, 1))),
        None
    );
    assert_eq!(classify_direct_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)), None);
    assert_eq!(
        classify_direct_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))),
        None
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V6("2606:4700::1".parse::<Ipv6Addr>().unwrap())),
        Some(RouteKind::Ipv6)
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V6("2001:db8::1".parse::<Ipv6Addr>().unwrap())),
        None
    );
    assert_eq!(
        classify_direct_ip(IpAddr::V6("fe80::1".parse::<Ipv6Addr>().unwrap())),
        None
    );
    assert_eq!(classify_direct_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)), None);

    // Default OFF.
    assert!(!LanDirectConfig::default().enabled);

    let dir = tempfile::tempdir().unwrap();
    let (_sign_key, host_keys) = new_host_pair();
    let bridge = Arc::new(TestBridge::default());
    let svc = MobileRemoteService::new(
        dir.path(),
        host_keys,
        Arc::new(InMemoryPhoneStore::new()),
        Arc::clone(&bridge) as Arc<dyn RemoteBridgeHandler>,
        ListenerConfig::default(),
    )
    .unwrap();

    let tunnel_addr = svc.enable().await.unwrap();
    assert!(svc.lan_direct_routes().is_empty());

    // Opt-in with manual userspace Tailnet IP (`100.64.10.20:49152`).
    let direct_addr = svc
        .enable_lan_direct(LanDirectConfig {
            enabled: true,
            preferred_port: 0,
            manual_tailnet_addr: Some("100.64.10.20:49152".to_owned()),
        })
        .await
        .unwrap()
        .expect("direct listener binds when enabled");
    assert!(
        svc.lan_direct_routes()
            .iter()
            .any(|r| r.addr == "100.64.10.20:49152" && r.kind == RouteKind::Tailnet)
    );

    // Direct listener MUST reject `/remote/v1/pair` with `404` (WS-only).
    let mut sock = TcpStream::connect((Ipv4Addr::LOCALHOST, direct_addr.port()))
        .await
        .unwrap();
    let req = format!(
        "POST {MOBILE_REMOTE_PAIR_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        direct_addr.port()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut resp = String::new();
    sock.read_to_string(&mut resp).await.unwrap();
    assert!(resp.starts_with("HTTP/1.1 404 "), "got: {resp}");

    // Pair over loopback tunnel and connect with fast heartbeat & loopback direct enabled.
    let pairing = svc.start_pairing("https://tunnel.example").unwrap();
    let qr = QrPayload::decode(&pairing.qr_uri).unwrap();
    let endpoint = RemoteEndpoint::LoopbackWs {
        port: tunnel_addr.port(),
    };
    let (_pk, phone_keys) = generate_phone_keypair();
    let paired = pair_with_host(&endpoint, &qr, &phone_keys, "Direct Phone", now_unix_ms())
        .await
        .unwrap();

    // Clear routes first so initial route stays TunnelOrRelay.
    svc.push_direct_routes(Vec::new());
    let (conn, _rx) = connect_managed_with_options(
        &endpoint,
        &paired,
        Arc::clone(&phone_keys),
        true,
        PhoneConnectionOptions {
            heartbeat_interval: Duration::from_millis(200),
            heartbeat_timeout: Duration::from_millis(600),
            direct_probe_timeout: Duration::from_secs(2),
            enable_direct_upgrade: true,
            allow_loopback_direct: true,
        },
    )
    .await
    .unwrap();
    let mut route_rx = conn.subscribe_route();
    assert_eq!(conn.active_route(), ActiveTransportRoute::TunnelOrRelay);

    // Hold one RPC in flight to prove hot-swap waits for the idle window (`in_flight_rpcs == 0`).
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    *bridge.status_gate.lock() = Some((Arc::clone(&entered), Arc::clone(&release)));
    let call_conn = conn.clone();
    let in_flight = tokio::spawn(async move { call_conn.call("status", json!({})).await });
    entered.notified().await;

    let direct_sock = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), direct_addr.port());
    svc.push_direct_routes(vec![DirectRoute {
        addr: direct_sock.to_string(),
        kind: RouteKind::Tailnet,
    }]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        conn.active_route(),
        ActiveTransportRoute::TunnelOrRelay,
        "must not hot-swap while an RPC is in flight"
    );

    release.notify_one();
    assert_eq!(in_flight.await.unwrap().unwrap()["ok"], true);

    tokio::time::timeout(Duration::from_secs(2), async {
        while *route_rx.borrow() != ActiveTransportRoute::TailnetDirect(direct_sock) {
            route_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(conn.call("status", json!({})).await.unwrap()["ok"], true);

    // Drop Direct listener -> seamless fallback to TunnelOrRelay; RPCs continue working.
    svc.disable_lan_direct().await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while *route_rx.borrow() != ActiveTransportRoute::TunnelOrRelay {
            route_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(conn.call("status", json!({})).await.unwrap()["ok"], true);

    // Also verify LAN route maps to ActiveTransportRoute::LanDirect.
    let lan_addr = svc
        .enable_lan_direct(LanDirectConfig {
            enabled: true,
            preferred_port: 0,
            manual_tailnet_addr: None,
        })
        .await
        .unwrap()
        .unwrap();
    let lan_sock = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), lan_addr.port());
    svc.push_direct_routes(vec![DirectRoute {
        addr: lan_sock.to_string(),
        kind: RouteKind::Lan,
    }]);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !matches!(*route_rx.borrow(), ActiveTransportRoute::LanDirect(s) if s.port() == lan_addr.port()) {
            route_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(conn.call("status", json!({})).await.unwrap()["ok"], true);

    conn.close();
    svc.disable().await;
}
