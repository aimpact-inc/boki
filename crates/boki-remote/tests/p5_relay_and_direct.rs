#![allow(clippy::unwrap_used)]

use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use boki_relay::{MemoryWakeRecorder, PushWakeReason, RelayServer};
use boki_remote::{BokiPhones, PhoneRemoteMethod, RemoteBridgeHandler, RemoteRpcResult};
use byok_relay_wire::{
    CLOSE_CODE_SUPERSEDED, HostReady, PushWakeProvider, PushWakeTarget, host_ws_url,
    sign_host_hello,
};
use byok_remote::{
    InMemoryPhoneStore, ListenerConfig, MOBILE_REMOTE_PAIR_PATH, MobileRemoteService,
    PairedPhoneStore, PhoneInbound, RelayConfig, RelayConnectionState, RemoteEndpoint,
    RevocationStore, connect_managed, generate_phone_keypair, now_unix_ms, pair_with_host,
    resolve_pairing_endpoint,
};
use byok_wire::direct_channel::{HostKeys, PhoneId, QrPayload};
use byok_wire::hpke::P256PrivateKey;
use futures_util::{SinkExt, StreamExt};
use p256::elliptic_curve::rand_core::{TryCryptoRng, TryRng};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;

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
}

impl RemoteBridgeHandler for TestBridge {
    fn call<'a>(
        &'a self,
        _phone_id: &'a PhoneId,
        method: PhoneRemoteMethod,
        _params: Value,
    ) -> Pin<Box<dyn Future<Output = RemoteRpcResult> + Send + 'a>> {
        let large_report = self.large_report;
        Box::pin(async move {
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
async fn relay_pairing_rpc_events_revocation_and_wake_against_real_server() {
    let dir = tempfile::tempdir().unwrap();
    let (sign_key, host_keys) = new_host_pair();
    let host_key_id = host_keys.identity().id().to_string();
    let wake_recorder = Arc::new(MemoryWakeRecorder::new());
    let relay = RelayServer::bind_with_wake(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        Arc::clone(&wake_recorder) as Arc<dyn boki_relay::PushWakeAdapter>,
    )
    .await
    .unwrap();
    let relay_addr = relay.local_addr();
    let relay_base = format!("http://127.0.0.1:{}", relay_addr.port());

    let store = Arc::new(InMemoryPhoneStore::new());
    let bridge = Arc::new(TestBridge { large_report: true });
    let svc = MobileRemoteService::new(
        dir.path(),
        Arc::clone(&host_keys),
        RevocationStore::open(dir.path()).unwrap(),
        Arc::clone(&store) as Arc<dyn PairedPhoneStore>,
        Arc::new(BokiPhones(bridge)),
        ListenerConfig::default(),
    );

    let mut cfg = RelayConfig::new(&relay_base, sign_key);
    cfg.allow_loopback_relay = true;
    cfg.wake_target = Some(PushWakeTarget {
        provider: PushWakeProvider::Noop,
        endpoint: String::new(),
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
        format!("{relay_base}/relay/v1/room/{host_key_id}")
    );

    // Mint HTTPS Relay QR (byok-wire enforces https:// in QR URIs), verify blank tunnel URL
    // auto-uses the QR's embedded room URL, and route test traffic through loopback RelayServer.
    let qr_room_url = format!("https://relay.example/relay/v1/room/{host_key_id}");
    let pairing = svc.start_pairing(&qr_room_url).unwrap();
    let qr = QrPayload::decode(&pairing.qr_uri).unwrap();
    assert_eq!(
        resolve_pairing_endpoint("", &qr, false).unwrap(),
        RemoteEndpoint::from_wss_url(&qr_room_url).unwrap()
    );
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

    // Large > 8 KiB chunked RPC reply reassembles cleanly over the real RelayServer.
    let report = conn.call("thread.report", json!({})).await.unwrap();
    assert_eq!(report["ok"], true);
    let items = report["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 600);
    assert_eq!(
        items[599]["ref"].as_str().unwrap(),
        format!("b-0599-{}", "x".repeat(40))
    );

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

    // Revocation propagates as a signed RevocationNotice through RelayServer.
    svc.revoke_phone(&phone_keys.id().to_string())
        .await
        .unwrap();
    let revoked = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(revoked, PhoneInbound::Revoked { .. }));

    // Disconnecting Host causes `/remote/v1/pair` to return 503 and fire the registered wake hook.
    svc.disable_relay().await;
    assert_eq!(svc.relay_state(), RelayConnectionState::Disabled);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut sock = TcpStream::connect(relay_addr).await.unwrap();
    let req = format!(
        "POST /relay/v1/room/{host_key_id}{MOBILE_REMOTE_PAIR_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        relay_addr.port()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut resp = String::new();
    sock.read_to_string(&mut resp).await.unwrap();
    assert!(resp.starts_with("HTTP/1.1 503 "), "got: {resp}");
    let events = wake_recorder.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].reason, PushWakeReason::PairRequest);
    assert_eq!(events[0].host_key_id, host_key_id);

    relay.shutdown().await;
}

#[tokio::test]
async fn relay_4000_supersede_enters_standby_with_zero_auto_reconnect_until_resume() {
    let dir = tempfile::tempdir().unwrap();
    let (sign_key, host_keys) = new_host_pair();
    let host_key_id = host_keys.identity().id().to_string();
    let relay = RelayServer::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let relay_base = format!("http://127.0.0.1:{}", relay.local_addr().port());
    let host_ws = host_ws_url(&relay_base, &host_key_id).unwrap();

    let svc = MobileRemoteService::new(
        dir.path(),
        Arc::clone(&host_keys),
        RevocationStore::open(dir.path()).unwrap(),
        Arc::new(InMemoryPhoneStore::new()),
        Arc::new(BokiPhones(Arc::new(TestBridge::default()))),
        ListenerConfig::default(),
    );

    let mut cfg = RelayConfig::new(&relay_base, sign_key.clone());
    cfg.allow_loopback_relay = true;
    cfg.instance_id = Some("host-a".to_owned());
    let mut state_rx = svc.enable_relay(cfg).await.unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        while !matches!(*state_rx.borrow(), RelayConnectionState::Connected { .. }) {
            state_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();

    // Connect a second authenticated Host with a different instanceId so the real RelayServer
    // closes Host A with code 4000 (`superseded_by_newer_host`).
    let (mut host_b_ws, _) = tokio_tungstenite::connect_async(&host_ws).await.unwrap();
    let hello_b = sign_host_hello(
        &sign_key.to_bytes(),
        &host_keys.identity().kem_key().to_bytes(),
        "host-b",
        now_unix_ms(),
    )
    .unwrap();
    host_b_ws
        .send(WsMessage::Text(
            serde_json::to_string(&hello_b).unwrap().into(),
        ))
        .await
        .unwrap();
    let ready_text = tokio::time::timeout(Duration::from_secs(2), host_b_ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_text()
        .unwrap();
    let ready: HostReady = serde_json::from_str(ready_text.as_str()).unwrap();
    assert!(ready.superseded_previous);

    tokio::time::timeout(Duration::from_secs(2), async {
        while *state_rx.borrow() != RelayConnectionState::Superseded {
            state_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();

    // Standby must perform zero auto-reconnect attempts past the normal 200ms backoff window;
    // Host B must remain undisturbed (no close frame).
    assert!(
        tokio::time::timeout(Duration::from_millis(600), host_b_ws.next())
            .await
            .is_err(),
        "superseded host A must not auto-reconnect and displace host B"
    );
    assert_eq!(svc.relay_state(), RelayConnectionState::Superseded);

    // Explicit `resume_relay()` reconnects cleanly and supersedes Host B with code 4000.
    svc.resume_relay().unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !matches!(*state_rx.borrow(), RelayConnectionState::Connected { .. }) {
            state_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let close_msg = tokio::time::timeout(Duration::from_secs(2), host_b_ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    if let WsMessage::Close(Some(frame)) = close_msg {
        assert_eq!(u16::from(frame.code), CLOSE_CODE_SUPERSEDED);
    } else {
        panic!("expected close 4000 on host B, got {close_msg:?}");
    }

    svc.disable_relay().await;
    relay.shutdown().await;
}
