#![allow(clippy::wildcard_enum_match_arm)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use boki_relay::{
    MemoryWakeRecorder, PushWakeAdapter, PushWakeEvent, PushWakeReason, RelayServer, WakeError,
    WebhookWakeAdapter, now_unix_ms,
};
use byok_relay_wire::{
    CLOSE_CODE_HOST_RECONNECTED, CLOSE_CODE_RECONNECTED_SAME_INSTANCE, CLOSE_CODE_SUPERSEDED,
    CLOSE_CODE_UNAUTHORIZED_HOST, CLOSE_REASON_HOST_RECONNECTED,
    CLOSE_REASON_RECONNECTED_SAME_INSTANCE, CLOSE_REASON_SUPERSEDED,
    CLOSE_REASON_UNAUTHORIZED_HOST, FrameKind, HOST_HELLO_MAX_CLOCK_SKEW_MS, HostHello,
    HostToRelayMessage, MAX_PAIR_BODY_BYTES, MAX_PHONES_PER_ROOM, PushWakeProvider, PushWakeTarget,
    RelayToHostMessage, compute_host_key_id, decode_base64url, encode_base64url,
    host_hello_signing_bytes, host_ws_url, room_url, sign_host_hello, verify_host_hello,
};
use futures_util::{SinkExt, StreamExt};
use p256::SecretKey;
use p256::ecdsa::SigningKey;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct TestHostIdentity {
    sign_priv: [u8; 32],
    sign_pub_65: [u8; 65],
    kem_pub_65: [u8; 65],
    host_key_id: String,
}

impl TestHostIdentity {
    fn generate() -> Self {
        let sign_priv = random_scalar();
        let kem_priv = random_scalar();
        let sign_sk = SigningKey::from_slice(&sign_priv).expect("valid signing scalar");
        let kem_sk = SecretKey::from_slice(&kem_priv).expect("valid kem scalar");
        let sign_pub_65: [u8; 65] = sign_sk
            .verifying_key()
            .to_sec1_point(false)
            .as_bytes()
            .try_into()
            .expect("65-byte SEC1 sign key");
        let kem_pub_65: [u8; 65] = kem_sk
            .public_key()
            .to_sec1_point(false)
            .as_bytes()
            .try_into()
            .expect("65-byte SEC1 kem key");
        let host_key_id = compute_host_key_id(&sign_pub_65, &kem_pub_65);
        Self {
            sign_priv,
            sign_pub_65,
            kem_pub_65,
            host_key_id,
        }
    }

    fn sign_hello(&self, instance_id: &str, timestamp_ms: u64) -> HostHello {
        sign_host_hello(&self.sign_priv, &self.kem_pub_65, instance_id, timestamp_ms)
            .expect("valid HostHello")
    }
}

fn random_scalar() -> [u8; 32] {
    loop {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("OS CSPRNG");
        if SecretKey::from_slice(&bytes).is_ok() {
            return bytes;
        }
    }
}

fn loopback_addr() -> SocketAddr {
    "127.0.0.1:0".parse().expect("loopback socket addr")
}

async fn connect_host(
    addr: SocketAddr,
    id: &TestHostIdentity,
    instance_id: &str,
) -> (WsClient, bool) {
    let url = host_ws_url(&format!("http://{addr}"), &id.host_key_id).expect("host ws url");
    let (mut ws, resp) = connect_async(&url).await.expect("host ws upgrade");
    assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
    let hello = id.sign_hello(instance_id, now_unix_ms());
    let json = serde_json::to_string(&hello).expect("serialize HostHello");
    ws.send(WsMessage::Text(json.into()))
        .await
        .expect("send HostHello");
    let ready = recv_relay_msg(&mut ws).await;
    match ready {
        RelayToHostMessage::HostReady {
            version,
            host_key_id,
            superseded_previous,
        } => {
            assert_eq!(version, 1);
            assert_eq!(host_key_id, id.host_key_id);
            (ws, superseded_previous)
        }
        other => panic!("expected host_ready, got {other:?}"),
    }
}

async fn connect_phone(addr: SocketAddr, host_key_id: &str) -> WsClient {
    let url = format!("ws://{addr}/relay/v1/room/{host_key_id}/remote/v1/ws");
    let (ws, resp) = connect_async(&url).await.expect("phone ws upgrade");
    assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
    ws
}

async fn recv_relay_msg(ws: &mut WsClient) -> RelayToHostMessage {
    let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("timed out waiting for host ws frame")
        .expect("host ws closed unexpectedly")
        .expect("host ws read error");
    match frame {
        WsMessage::Text(text) => serde_json::from_str::<RelayToHostMessage>(text.as_str())
            .expect("valid RelayToHostMessage"),
        other => panic!("expected text frame on host ws, got {other:?}"),
    }
}

async fn send_host_msg(ws: &mut WsClient, msg: &HostToRelayMessage) {
    let text = serde_json::to_string(msg).expect("serialize HostToRelayMessage");
    ws.send(WsMessage::Text(text.into()))
        .await
        .expect("send host msg");
}

async fn recv_close(ws: &mut WsClient) -> (u16, String) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = tokio::time::timeout(remaining, ws.next())
            .await
            .expect("timed out waiting for close frame")
            .expect("stream ended without close frame")
            .expect("ws error waiting for close");
        if let WsMessage::Close(Some(close)) = frame {
            return (u16::from(close.code), close.reason.to_string());
        }
    }
}

async fn raw_http_request(
    addr: SocketAddr,
    request_bytes: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.expect("connect tcp");
    stream
        .write_all(request_bytes)
        .await
        .expect("write request");
    stream.flush().await.expect("flush request");

    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(12), stream.read_to_end(&mut response))
        .await
        .expect("http response timeout")
        .expect("read response");

    let split = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http header separator");
    let head_str = String::from_utf8_lossy(&response[..split]);
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status");
    let headers = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()))
        })
        .collect();
    (status, headers, response[split + 4..].to_vec())
}

async fn http_get(addr: SocketAddr, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    raw_http_request(addr, req.as_bytes()).await
}

async fn http_post(
    addr: SocketAddr,
    path: &str,
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut req = Vec::with_capacity(head.len() + body.len());
    req.extend_from_slice(head.as_bytes());
    req.extend_from_slice(body);
    raw_http_request(addr, &req).await
}

#[test]
fn wire_host_hello_auth_and_url_helpers() {
    let id = TestHostIdentity::generate();
    let now = 1_798_190_000_000u64;
    let hello = id.sign_hello("desktop-01", now);

    // Byte-exact JSON schema verification.
    let val: Value = serde_json::to_value(&hello).expect("json value");
    let obj = val.as_object().expect("json object");
    assert_eq!(obj.get("type").and_then(Value::as_str), Some("host_hello"));
    assert_eq!(obj.get("version").and_then(Value::as_u64), Some(1));
    assert_eq!(
        obj.get("hostKeyId").and_then(Value::as_str),
        Some(id.host_key_id.as_str())
    );
    assert_eq!(
        obj.get("instanceId").and_then(Value::as_str),
        Some("desktop-01")
    );
    assert_eq!(obj.get("timestampMs").and_then(Value::as_u64), Some(now));
    assert_eq!(obj.len(), 8);
    assert!(!hello.host_key_id.contains('='));
    assert!(!hello.host_sign_public_key.contains('='));
    assert!(!hello.host_kem_public_key.contains('='));
    assert!(!hello.signature.contains('='));
    assert_eq!(hello.host_key_id.len(), 43);
    assert_eq!(
        decode_base64url(&hello.signature).expect("sig bytes").len(),
        64
    );

    // Signing domain check matches frozen contract byte-for-byte.
    let signed = host_hello_signing_bytes(&hello.host_key_id, "desktop-01", now);
    let expected = format!(
        "boki-relay-host-auth-v1\n{}\ndesktop-01\n{now}",
        hello.host_key_id
    );
    assert_eq!(signed, expected.as_bytes());

    // Valid & exact boundary skew (±300_000 ms) accepted.
    assert!(verify_host_hello(&hello, &id.host_key_id, now).is_ok());
    assert!(verify_host_hello(&hello, &id.host_key_id, now + HOST_HELLO_MAX_CLOCK_SKEW_MS).is_ok());
    assert!(verify_host_hello(&hello, &id.host_key_id, now - HOST_HELLO_MAX_CLOCK_SKEW_MS).is_ok());

    // Skew past ±300_000 ms rejected.
    assert!(
        verify_host_hello(
            &hello,
            &id.host_key_id,
            now + HOST_HELLO_MAX_CLOCK_SKEW_MS + 1
        )
        .is_err()
    );
    assert!(
        verify_host_hello(
            &hello,
            &id.host_key_id,
            now - HOST_HELLO_MAX_CLOCK_SKEW_MS - 1
        )
        .is_err()
    );

    // Mismatched URL room ID, bad signature, equal keys, and invalid instanceId rejected.
    let other = TestHostIdentity::generate();
    assert!(verify_host_hello(&hello, &other.host_key_id, now).is_err());

    let mut bad_sig = hello.clone();
    let mut sig_bytes = decode_base64url(&bad_sig.signature).expect("sig");
    sig_bytes[0] ^= 0x01;
    bad_sig.signature = encode_base64url(&sig_bytes);
    assert!(verify_host_hello(&bad_sig, &id.host_key_id, now).is_err());

    assert!(sign_host_hello(&id.sign_priv, &id.sign_pub_65, "desktop-01", now).is_err());
    assert!(sign_host_hello(&id.sign_priv, &id.kem_pub_65, "bad space", now).is_err());
    assert!(sign_host_hello(&id.sign_priv, &id.kem_pub_65, "", now).is_err());
    assert!(sign_host_hello(&id.sign_priv, &id.kem_pub_65, &"a".repeat(65), now).is_err());

    // Round-trip deserialize and reject unknown fields or wrong tag.
    let roundtrip: HostHello = serde_json::from_value(val.clone()).expect("roundtrip HostHello");
    assert_eq!(roundtrip, hello);
    let mut wrong_tag = obj.clone();
    wrong_tag.insert("type".to_owned(), json!("other"));
    assert!(serde_json::from_value::<HostHello>(Value::Object(wrong_tag)).is_err());
    let mut extra = obj.clone();
    extra.insert("extra".to_owned(), json!(true));
    assert!(serde_json::from_value::<HostHello>(Value::Object(extra)).is_err());

    // URL helpers.
    assert_eq!(
        room_url("https://relay.example.com/", &id.host_key_id).expect("room_url"),
        format!("https://relay.example.com/relay/v1/room/{}", id.host_key_id)
    );
    assert_eq!(
        host_ws_url("https://relay.example.com/", &id.host_key_id).expect("host_ws_url"),
        format!(
            "wss://relay.example.com/relay/v1/room/{}/host",
            id.host_key_id
        )
    );
    assert_eq!(
        host_ws_url("http://127.0.0.1:8787", &id.host_key_id).expect("loopback ws url"),
        format!("ws://127.0.0.1:8787/relay/v1/room/{}/host", id.host_key_id)
    );
    assert!(room_url("ftp://relay.example.com", &id.host_key_id).is_err());
    assert!(room_url("https://user:pass@relay.example.com", &id.host_key_id).is_err());
    assert!(room_url("https://relay.example.com?x=1", &id.host_key_id).is_err());
}

#[tokio::test]
async fn healthz_and_http_framing_hygiene() {
    let server = RelayServer::bind(loopback_addr()).await.expect("bind");
    let addr = server.local_addr();
    let id = TestHostIdentity::generate();

    let (status, _headers, body) = http_get(addr, "/healthz").await;
    assert_eq!(status, 200);
    let parsed: Value = serde_json::from_slice(&body).expect("healthz json");
    assert_eq!(
        parsed,
        json!({"ok": true, "service": "boki-relay", "version": 1})
    );

    let (status, _, _) = http_post(addr, "/healthz", b"").await;
    assert_eq!(status, 405);

    // Non-upgrade on WS endpoints returns 426.
    let (status, _, _) = http_get(addr, &format!("/relay/v1/room/{}/host", id.host_key_id)).await;
    assert_eq!(status, 426);
    let (status, _, _) = http_get(
        addr,
        &format!("/relay/v1/room/{}/remote/v1/ws", id.host_key_id),
    )
    .await;
    assert_eq!(status, 426);

    // Invalid room ID and query/traversal rejected.
    let (status, _, _) = http_get(addr, "/relay/v1/room/not-a-valid-id/host").await;
    assert_eq!(status, 400);
    let (status, _, _) = http_get(addr, "/healthz?probe=1").await;
    assert_eq!(status, 404);
    let (status, _, _) = http_get(addr, "/relay/v1/room/%2f/host").await;
    assert_eq!(status, 404);

    // Duplicate Content-Length rejected.
    let dup = format!(
        "POST /relay/v1/room/{}/remote/v1/pair HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 2\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        id.host_key_id
    );
    let (status, _, _) = raw_http_request(addr, dup.as_bytes()).await;
    assert_eq!(status, 400);

    // Oversized pair body rejected before body read.
    let big = format!(
        "POST /relay/v1/room/{}/remote/v1/pair HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        id.host_key_id,
        MAX_PAIR_BODY_BYTES + 1
    );
    let (status, _, _) = raw_http_request(addr, big.as_bytes()).await;
    assert_eq!(status, 413);

    server.shutdown().await;
}

#[tokio::test]
async fn unauthorized_host_closed_with_4001() {
    let server = RelayServer::bind(loopback_addr()).await.expect("bind");
    let addr = server.local_addr();
    let id = TestHostIdentity::generate();
    let other = TestHostIdentity::generate();
    let url = host_ws_url(&format!("http://{addr}"), &id.host_key_id).expect("url");

    // 1. Bad ECDSA signature.
    let (mut ws, _) = connect_async(&url).await.expect("ws");
    let mut bad = id.sign_hello("desktop-1", now_unix_ms());
    let mut sig = decode_base64url(&bad.signature).expect("sig");
    sig[3] ^= 0xff;
    bad.signature = encode_base64url(&sig);
    ws.send(WsMessage::Text(
        serde_json::to_string(&bad).expect("json").into(),
    ))
    .await
    .expect("send");
    assert_eq!(
        recv_close(&mut ws).await,
        (
            CLOSE_CODE_UNAUTHORIZED_HOST,
            CLOSE_REASON_UNAUTHORIZED_HOST.to_owned()
        )
    );

    // 2. HostKeyId mismatch (signed by `other` for room `id`).
    let (mut ws, _) = connect_async(&url).await.expect("ws");
    let wrong_room = other.sign_hello("desktop-1", now_unix_ms());
    ws.send(WsMessage::Text(
        serde_json::to_string(&wrong_room).expect("json").into(),
    ))
    .await
    .expect("send");
    assert_eq!(
        recv_close(&mut ws).await,
        (
            CLOSE_CODE_UNAUTHORIZED_HOST,
            CLOSE_REASON_UNAUTHORIZED_HOST.to_owned()
        )
    );

    // 3. Clock skew exceeded (>5m).
    let (mut ws, _) = connect_async(&url).await.expect("ws");
    let stale = id.sign_hello(
        "desktop-1",
        now_unix_ms() - HOST_HELLO_MAX_CLOCK_SKEW_MS - 5_000,
    );
    ws.send(WsMessage::Text(
        serde_json::to_string(&stale).expect("json").into(),
    ))
    .await
    .expect("send");
    assert_eq!(
        recv_close(&mut ws).await,
        (
            CLOSE_CODE_UNAUTHORIZED_HOST,
            CLOSE_REASON_UNAUTHORIZED_HOST.to_owned()
        )
    );

    // 4. Non-JSON / binary first frame.
    let (mut ws, _) = connect_async(&url).await.expect("ws");
    ws.send(WsMessage::Binary(vec![1, 2, 3].into()))
        .await
        .expect("send");
    assert_eq!(
        recv_close(&mut ws).await,
        (
            CLOSE_CODE_UNAUTHORIZED_HOST,
            CLOSE_REASON_UNAUTHORIZED_HOST.to_owned()
        )
    );

    server.shutdown().await;
}

#[tokio::test]
async fn host_supersede_4000_vs_same_instance_4002_and_phone_1012() {
    let server = RelayServer::bind(loopback_addr()).await.expect("bind");
    let addr = server.local_addr();
    let id = TestHostIdentity::generate();

    let (mut host_a, superseded_a) = connect_host(addr, &id, "instance-a").await;
    assert!(!superseded_a);

    let mut phone = connect_phone(addr, &id.host_key_id).await;
    match recv_relay_msg(&mut host_a).await {
        RelayToHostMessage::PhoneOpen { conn_id } => assert!(!conn_id.is_empty()),
        other => panic!("expected phone_open, got {other:?}"),
    }

    // Different instanceId supersedes old host with 4000 and closes attached phone with 1012.
    let (mut host_b, superseded_b) = connect_host(addr, &id, "instance-b").await;
    assert!(superseded_b);
    assert_eq!(
        recv_close(&mut host_a).await,
        (CLOSE_CODE_SUPERSEDED, CLOSE_REASON_SUPERSEDED.to_owned())
    );
    assert_eq!(
        recv_close(&mut phone).await,
        (
            CLOSE_CODE_HOST_RECONNECTED,
            CLOSE_REASON_HOST_RECONNECTED.to_owned()
        )
    );

    // Same instanceId replaces old socket with 4002.
    let (mut host_b2, superseded_b2) = connect_host(addr, &id, "instance-b").await;
    assert!(superseded_b2);
    assert_eq!(
        recv_close(&mut host_b).await,
        (
            CLOSE_CODE_RECONNECTED_SAME_INSTANCE,
            CLOSE_REASON_RECONNECTED_SAME_INSTANCE.to_owned()
        )
    );

    // Heartbeat still works on the winning host connection.
    send_host_msg(&mut host_b2, &HostToRelayMessage::Ping { ts: 42_000 }).await;
    assert_eq!(
        recv_relay_msg(&mut host_b2).await,
        RelayToHostMessage::Pong { ts: 42_000 }
    );

    server.shutdown().await;
}

#[tokio::test]
async fn pair_forwarder_200_429_retry_after_503_wake_and_504_timeout() {
    let wake = Arc::new(MemoryWakeRecorder::new());
    let server = RelayServer::bind_with_wake(loopback_addr(), wake.clone())
        .await
        .expect("bind");
    let addr = server.local_addr();
    let id = TestHostIdentity::generate();
    let pair_path = format!("/relay/v1/room/{}/remote/v1/pair", id.host_key_id);

    // Host connects, registers wake target, and disconnects.
    let (mut host, _) = connect_host(addr, &id, "desktop-wake").await;
    send_host_msg(
        &mut host,
        &HostToRelayMessage::WakeRegister {
            target: Some(PushWakeTarget {
                provider: PushWakeProvider::Noop,
                endpoint: String::new(),
                opaque_token: "opaque-wake-tok".to_owned(),
            }),
        },
    )
    .await;
    assert_eq!(
        recv_relay_msg(&mut host).await,
        RelayToHostMessage::WakeAck { registered: true }
    );
    let _ = host.close(None).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 503 + wake trigger while offline.
    let (status, _, body) = http_post(addr, &pair_path, br#"{"opaque":"pair-1"}"#).await;
    assert_eq!(status, 503);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).expect("503 json"),
        json!({"error": "host_offline"})
    );
    let events = wake.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].host_key_id, id.host_key_id);
    assert_eq!(events[0].reason, PushWakeReason::PairRequest);
    assert_eq!(events[0].target.opaque_token, "opaque-wake-tok");

    // Reconnect and test exact 200 opaque forwarding.
    let (mut host, _) = connect_host(addr, &id, "desktop-wake").await;
    let pair_payload = br#"{"v":1,"ciphertext":"opaque-base64url-_payload"}"#.to_vec();
    let req_task = tokio::spawn({
        let pair_path = pair_path.clone();
        let pair_payload = pair_payload.clone();
        async move { http_post(addr, &pair_path, &pair_payload).await }
    });
    let req_id = match recv_relay_msg(&mut host).await {
        RelayToHostMessage::PairRequest { req_id, body } => {
            assert_eq!(body.as_bytes(), pair_payload.as_slice());
            req_id
        }
        other => panic!("expected pair_request, got {other:?}"),
    };
    let reply_body = r#"{"ok":true,"sealed":"unchanged-opaque-reply"}"#;
    send_host_msg(
        &mut host,
        &HostToRelayMessage::PairResponse {
            req_id,
            status: 200,
            retry_after_secs: None,
            body: reply_body.to_owned(),
        },
    )
    .await;
    let (status, headers, body) = req_task.await.expect("pair join");
    assert_eq!(status, 200);
    assert!(headers.iter().all(|(k, _)| k != "retry-after"));
    assert_eq!(body, reply_body.as_bytes());

    // 429 with Retry-After passthrough.
    let req_task = tokio::spawn({
        let pair_path = pair_path.clone();
        async move { http_post(addr, &pair_path, br#"{}"#).await }
    });
    let req_id = match recv_relay_msg(&mut host).await {
        RelayToHostMessage::PairRequest { req_id, .. } => req_id,
        other => panic!("expected pair_request, got {other:?}"),
    };
    send_host_msg(
        &mut host,
        &HostToRelayMessage::PairResponse {
            req_id,
            status: 429,
            retry_after_secs: Some(7),
            body: r#"{"error":"rate_limit_exceeded"}"#.to_owned(),
        },
    )
    .await;
    let (status, headers, body) = req_task.await.expect("429 join");
    assert_eq!(status, 429);
    assert!(headers.iter().any(|(k, v)| k == "retry-after" && v == "7"));
    assert_eq!(body, br#"{"error":"rate_limit_exceeded"}"#);

    // 504 timeout when host does not respond within 10s.
    let req_task = tokio::spawn({
        let pair_path = pair_path.clone();
        async move { http_post(addr, &pair_path, br#"{"slow":true}"#).await }
    });
    let _ignored_req = recv_relay_msg(&mut host).await;
    let (status, _, body) = req_task.await.expect("504 join");
    assert_eq!(status, 504);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).expect("504 json"),
        json!({"error": "host_timeout"})
    );

    // Clearing wake target stops further wake triggers after disconnect.
    send_host_msg(
        &mut host,
        &HostToRelayMessage::WakeRegister { target: None },
    )
    .await;
    assert_eq!(
        recv_relay_msg(&mut host).await,
        RelayToHostMessage::WakeAck { registered: false }
    );
    let _ = host.close(None).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (status, _, _) = http_post(addr, &pair_path, br#"{}"#).await;
    assert_eq!(status, 503);
    assert_eq!(wake.events().len(), 1);

    server.shutdown().await;
}

#[tokio::test]
async fn multi_phone_text_and_binary_opaque_multiplexing() {
    let server = RelayServer::bind(loopback_addr()).await.expect("bind");
    let addr = server.local_addr();
    let id = TestHostIdentity::generate();

    let (mut host, _) = connect_host(addr, &id, "desktop-mux").await;
    let mut phone1 = connect_phone(addr, &id.host_key_id).await;
    let conn1 = match recv_relay_msg(&mut host).await {
        RelayToHostMessage::PhoneOpen { conn_id } => conn_id,
        other => panic!("expected phone_open 1, got {other:?}"),
    };
    let mut phone2 = connect_phone(addr, &id.host_key_id).await;
    let conn2 = match recv_relay_msg(&mut host).await {
        RelayToHostMessage::PhoneOpen { conn_id } => conn_id,
        other => panic!("expected phone_open 2, got {other:?}"),
    };
    assert_ne!(conn1, conn2);

    // Phone 1 sends opaque encrypted text envelope verbatim.
    let opaque_text =
        r#"{"v":1,"suite":"byok-direct-v1.p256.hkdf-sha256.aes-256-gcm","ct":"-_AbCdEf0123"}"#;
    phone1
        .send(WsMessage::Text(opaque_text.into()))
        .await
        .expect("phone1 text");
    assert_eq!(
        recv_relay_msg(&mut host).await,
        RelayToHostMessage::Frame {
            conn_id: conn1.clone(),
            kind: FrameKind::Text,
            data: opaque_text.to_owned(),
        }
    );

    // Phone 2 sends binary bytes exercising `-`, `_` and non-multiple-of-3 length (no `=` padding).
    let raw_bin = vec![0xfb, 0xef, 0xff, 0xfe, 0x01];
    phone2
        .send(WsMessage::Binary(raw_bin.clone().into()))
        .await
        .expect("phone2 binary");
    match recv_relay_msg(&mut host).await {
        RelayToHostMessage::Frame {
            conn_id,
            kind,
            data,
        } => {
            assert_eq!(conn_id, conn2);
            assert_eq!(kind, FrameKind::Binary);
            assert!(!data.contains('='));
            assert!(!data.contains('+'));
            assert!(!data.contains('/'));
            assert_eq!(decode_base64url(&data).expect("decode"), raw_bin);
        }
        other => panic!("expected binary frame, got {other:?}"),
    }

    // Host sends distinct replies back to phone1 (text) and phone2 (binary).
    send_host_msg(
        &mut host,
        &HostToRelayMessage::Frame {
            conn_id: conn1.clone(),
            kind: FrameKind::Text,
            data: "reply-for-phone-1".to_owned(),
        },
    )
    .await;
    let reply_bin = vec![0x00, 0xfb, 0xff, 0x42];
    send_host_msg(
        &mut host,
        &HostToRelayMessage::Frame {
            conn_id: conn2.clone(),
            kind: FrameKind::Binary,
            data: encode_base64url(&reply_bin),
        },
    )
    .await;

    let msg1 = phone1.next().await.expect("p1 frame").expect("ok");
    assert_eq!(msg1, WsMessage::Text("reply-for-phone-1".into()));
    let msg2 = phone2.next().await.expect("p2 frame").expect("ok");
    assert_eq!(msg2, WsMessage::Binary(reply_bin.into()));

    // Phone 1 closes -> Host receives phone_close for conn1.
    phone1.close(None).await.expect("close p1");
    match recv_relay_msg(&mut host).await {
        RelayToHostMessage::PhoneClose { conn_id, .. } => assert_eq!(conn_id, conn1),
        other => panic!("expected phone_close for conn1, got {other:?}"),
    }

    // Host closes Phone 2 -> Phone 2 gets close frame and Host gets NO duplicate phone_close.
    send_host_msg(
        &mut host,
        &HostToRelayMessage::PhoneClose {
            conn_id: conn2.clone(),
            code: 1000,
            reason: "done".to_owned(),
        },
    )
    .await;
    assert_eq!(recv_close(&mut phone2).await, (1000, "done".to_owned()));
    assert!(
        tokio::time::timeout(Duration::from_millis(120), host.next())
            .await
            .is_err(),
        "host-initiated phone_close must not echo back"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn room_enforces_16_phone_cap() {
    let server = RelayServer::bind(loopback_addr()).await.expect("bind");
    let addr = server.local_addr();
    let id = TestHostIdentity::generate();
    let (mut host, _) = connect_host(addr, &id, "desktop-cap").await;

    let mut phones = Vec::with_capacity(MAX_PHONES_PER_ROOM);
    for _ in 0..MAX_PHONES_PER_ROOM {
        phones.push(connect_phone(addr, &id.host_key_id).await);
        match recv_relay_msg(&mut host).await {
            RelayToHostMessage::PhoneOpen { .. } => {}
            other => panic!("expected phone_open, got {other:?}"),
        }
    }

    // 17th phone is rejected with HTTP 429 room_full.
    let ws_url = format!("ws://{addr}/relay/v1/room/{}/remote/v1/ws", id.host_key_id);
    let err = connect_async(&ws_url)
        .await
        .expect_err("17th phone must fail");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        other => panic!("expected HTTP 429 for room_full, got {other:?}"),
    }

    // Closing one phone frees a slot for a new connection.
    let mut dropped = phones.pop().expect("phone 16");
    dropped.close(None).await.expect("close");
    match recv_relay_msg(&mut host).await {
        RelayToHostMessage::PhoneClose { .. } => {}
        other => panic!("expected phone_close, got {other:?}"),
    }
    let _replacement = connect_phone(addr, &id.host_key_id).await;
    match recv_relay_msg(&mut host).await {
        RelayToHostMessage::PhoneOpen { .. } => {}
        other => panic!("expected replacement phone_open, got {other:?}"),
    }

    server.shutdown().await;
}

#[tokio::test]
async fn wake_register_webhook_delivery_and_clear() {
    // Minimal loopback webhook receiver.
    let webhook_listener = TcpListener::bind(loopback_addr())
        .await
        .expect("bind webhook");
    let webhook_addr = webhook_listener.local_addr().expect("webhook addr");
    let (captured_tx, captured_rx) = oneshot::channel::<String>();
    let webhook_task = tokio::spawn(async move {
        let (mut sock, _) = webhook_listener.accept().await.expect("accept webhook");
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        let header_end = loop {
            let n = sock.read(&mut chunk).await.expect("read webhook");
            assert!(n > 0, "unexpected EOF reading webhook request");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let content_len: usize = head
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())?
            })
            .expect("webhook Content-Length");
        while buf.len() < header_end + content_len {
            let n = sock.read(&mut chunk).await.expect("read webhook body");
            assert!(n > 0, "unexpected EOF reading webhook body");
            buf.extend_from_slice(&chunk[..n]);
        }
        let text = String::from_utf8_lossy(&buf[..header_end + content_len]).to_string();
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await;
        let _ = captured_tx.send(text);
    });

    let adapter = Arc::new(WebhookWakeAdapter::new(true, Duration::from_secs(5)));
    let server = RelayServer::bind_with_wake(loopback_addr(), adapter.clone())
        .await
        .expect("bind relay");
    let addr = server.local_addr();
    let id = TestHostIdentity::generate();

    // Register webhook wake target.
    let (mut host, _) = connect_host(addr, &id, "desktop-hook").await;
    send_host_msg(
        &mut host,
        &HostToRelayMessage::WakeRegister {
            target: Some(PushWakeTarget {
                provider: PushWakeProvider::Webhook,
                endpoint: format!("http://{webhook_addr}/wake"),
                opaque_token: "tok-abc-123".to_owned(),
            }),
        },
    )
    .await;
    assert_eq!(
        recv_relay_msg(&mut host).await,
        RelayToHostMessage::WakeAck { registered: true }
    );

    // Invalid target rejected without breaking existing registration.
    send_host_msg(
        &mut host,
        &HostToRelayMessage::WakeRegister {
            target: Some(PushWakeTarget {
                provider: PushWakeProvider::Webhook,
                endpoint: "ftp://invalid".to_owned(),
                opaque_token: "x".to_owned(),
            }),
        },
    )
    .await;
    assert_eq!(
        recv_relay_msg(&mut host).await,
        RelayToHostMessage::WakeAck { registered: false }
    );

    // Disconnect host -> phone WS attempt gets 503 and fires webhook wake.
    let _ = host.close(None).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let ws_url = format!("ws://{addr}/relay/v1/room/{}/remote/v1/ws", id.host_key_id);
    let err = connect_async(&ws_url).await.expect_err("offline phone ws");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        }
        other => panic!("expected HTTP 503, got {other:?}"),
    }

    let raw_req = tokio::time::timeout(Duration::from_secs(3), captured_rx)
        .await
        .expect("webhook timeout")
        .expect("webhook channel");
    let (_, body) = raw_req.split_once("\r\n\r\n").expect("webhook body");
    let payload: Value = serde_json::from_str(body).expect("webhook json");
    assert_eq!(payload["hostKeyId"], id.host_key_id);
    assert_eq!(payload["reason"], "phone_ws");
    assert_eq!(payload["opaqueToken"], "tok-abc-123");
    assert!(payload["timestampMs"].is_u64());
    webhook_task.await.expect("webhook task");

    // Reconnect and clear wake target with target: null.
    let (mut host, _) = connect_host(addr, &id, "desktop-hook").await;
    send_host_msg(
        &mut host,
        &HostToRelayMessage::WakeRegister { target: None },
    )
    .await;
    assert_eq!(
        recv_relay_msg(&mut host).await,
        RelayToHostMessage::WakeAck { registered: false }
    );

    // Keyless stubs fail closed without embedded credentials.
    let stub_err = adapter
        .wake(PushWakeEvent {
            host_key_id: id.host_key_id.clone(),
            reason: PushWakeReason::PhoneWs,
            target: PushWakeTarget {
                provider: PushWakeProvider::ApnsStub,
                endpoint: String::new(),
                opaque_token: "device-tok".to_owned(),
            },
            timestamp_ms: now_unix_ms(),
        })
        .await
        .expect_err("apns_stub must fail closed");
    assert_eq!(stub_err, WakeError::KeylessStub("apns_stub"));

    let prod_adapter = WebhookWakeAdapter::default();
    let http_err = prod_adapter
        .wake(PushWakeEvent {
            host_key_id: id.host_key_id,
            reason: PushWakeReason::PairRequest,
            target: PushWakeTarget {
                provider: PushWakeProvider::Webhook,
                endpoint: "http://127.0.0.1:9999/wake".to_owned(),
                opaque_token: "tok".to_owned(),
            },
            timestamp_ms: now_unix_ms(),
        })
        .await
        .expect_err("default WebhookWakeAdapter must reject http://");
    assert!(matches!(http_err, WakeError::InvalidTarget(_)));

    server.shutdown().await;
}
