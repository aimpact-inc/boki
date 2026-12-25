//! End-to-end integration test proving all five real-backend requirements against
//! `byok-rust` (`feat/boki-sdk-p1-p3`) and `boki-remote`:
//!
//! 1. Desktop in-process Personal Host (`0` TCP listener ports when Mobile Remote is off).
//! 2. 2-message coalesced `Reply::Turn` keeping both owner bubbles stable.
//! 3. `Live` progress replay on reconnect without duplicate `seq`.
//! 4. `ToolGate` head approval (`PendingApproval` -> `decide_approval` -> device `task.approve`).
//! 5. Mobile `PhoneSession` over `boki-remote` pairing, approving, refusing `AlwaysAllow` /
//!    non-Ask `thread.act`, and getting blocked mid-flight by Desktop `PhoneCommitCoordinator`
//!    revocation (`0600` snapshot-external `revocations.json`).

use std::convert::Infallible;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use boki_app::bridge::{MemorySecrets, PersonalHostBridge, PersonalHostConfig, decide_send_once};
use boki_app::store::{BokiState, HostReceipt, MessageAuthor, ReceiptReply, TurnId};
use boki_remote::{
    HostKeys, P256PrivateKey, PhoneClient, PhoneKeys, QrPayload, RemoteEndpoint, pair_with_host,
    revocations_path,
};
use byok_bot_collaboration::rules::{
    Coalesce, Command as BotCommand, Decision as BotDecision, Reply as BotReply, Row as BotRow,
    Title, decide as bot_decide,
};
use byok_bot_collaboration::{BotId, ThreadId, TurnId as BotTurnId};
use byok_device::http::IN_PROCESS_ORIGIN;
use byok_host::http::{Owner, Seen};
use byok_host::runs::{ApprovalVerdict, Work};
use byok_kernel::run::{Home, Retry};
use byok_kernel::{AttemptId, InstallationId, RunId, TenantId};
use byok_store::Applied;
use byok_wire::v9::{MessageType, Payload};
use bytes::Bytes;
use http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use p256::elliptic_curve::rand_core::{TryCryptoRng, TryRng};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, Default)]
struct TestOsRng;

impl TryRng for TestOsRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut bytes = [0u8; 4];
        self.try_fill_bytes(&mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut bytes = [0u8; 8];
        self.try_fill_bytes(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Self::Error> {
        getrandom::fill(dest).expect("OS CSPRNG");
        Ok(())
    }
}

impl TryCryptoRng for TestOsRng {}

fn generate_host_keys() -> (P256PrivateKey, Arc<HostKeys>) {
    let mut rng = TestOsRng;
    let sign = P256PrivateKey::generate(&mut rng);
    let kem = P256PrivateKey::generate(&mut rng);
    let keys = Arc::new(HostKeys::new(sign.clone(), kem).expect("host keys"));
    (sign, keys)
}

fn generate_phone_keys() -> Arc<PhoneKeys> {
    let mut rng = TestOsRng;
    Arc::new(PhoneKeys::new(P256PrivateKey::generate(&mut rng)))
}

async fn post_inproc(
    bridge: &PersonalHostBridge,
    path: &str,
    bearer: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(format!("{IN_PROCESS_ORIGIN}{path}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let req = builder
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("request");
    let resp = bridge.app().handle(req).await;
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn poll_events_inproc(bridge: &PersonalHostBridge, bearer: &str, after: u64) -> Value {
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "{IN_PROCESS_ORIGIN}/byok/events?after={after}&wait=0"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .body(Full::new(Bytes::new()))
        .expect("poll req");
    let resp = bridge.app().handle(req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("poll body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("poll json")
}

fn env_msg(num: u8, kind: &str, task_id: &str, payload: Value) -> Value {
    json!({
        "v": 9,
        "type": kind,
        "id": format!("00000000-0000-4000-8000-{num:012}"),
        "ts": "2027-01-15T08:00:00.000Z",
        "task_id": task_id,
        "payload": payload,
    })
}

async fn post_messages(bridge: &PersonalHostBridge, token: &str, messages: Vec<Value>) -> Value {
    let (status, resp) = post_inproc(
        bridge,
        "/byok/messages",
        Some(token),
        json!({ "messages": messages }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "messages failed: {resp}");
    resp
}

async fn pair_test_device(bridge: &PersonalHostBridge) -> (String, String) {
    let issued = bridge
        .app()
        .issue_pairing_code(Owner {
            tenant: bridge.tenant_id().clone(),
            product: "boki-desktop".into(),
        })
        .await
        .expect("issue code");
    let installation = bridge
        .identity()
        .pair(&issued.code)
        .await
        .expect("in-process identity pair");
    let token = bridge
        .identity()
        .access_token()
        .await
        .expect("access token")
        .expose()
        .to_owned();
    (installation.device_id.as_str().to_owned(), token)
}

fn step_seq(step: &byok_host::http::Step) -> u64 {
    let encoded = Payload::from(step.progress.clone()).encode();
    let parsed: Value = serde_json::from_str(&encoded).expect("step json");
    parsed["seq"].as_u64().expect("step seq")
}

async fn offer_and_start_run(
    bridge: &PersonalHostBridge,
    run_name: &str,
    device_id: &str,
    token: &str,
) -> (RunId, AttemptId) {
    let run = RunId::new(run_name).expect("run id");
    let attempt = AttemptId::new(format!("{run_name}.1")).expect("attempt id");
    let offer_json = json!({
        "instruction": "do work",
        "agentRef": { "agentId": "boki-main", "profileRevision": "1" },
        "session": { "mode": "fresh" },
        "target": { "lane": "harness", "harnessId": "pi", "selection": { "mode": "device-default" } },
        "egressPolicy": {
            "policyRevision": "default-v1",
            "activity": {
                "delivery": "latest-value",
                "maxCoalesceMs": 250,
                "maxEventBytes": 262_144,
            },
            "reliable": {
                "maxPendingEventsPerAgent": 256,
                "maxPendingBytesPerAgent": 4_194_304,
                "maxPendingBytesPerTenant": 16_777_216,
            },
            "transfers": {
                "workspace": "disabled",
                "transcript": "disabled",
                "artifact": "disabled",
            },
        },
    });
    let Payload::TaskOffer(offer) =
        Payload::decode(MessageType::TaskOffer, &offer_json.to_string()).expect("decode offer")
    else {
        unreachable!()
    };
    let now_ms = bridge.app().environment.now();
    let applied = bridge
        .app()
        .runs
        .submit(
            bridge.tenant_id(),
            Work {
                run: run.clone(),
                installation: InstallationId::new(device_id).expect("inst"),
                offer: *offer,
                home: Home::Writer,
                wait: 60_000,
                retry: Retry::default(),
            },
            now_ms,
        )
        .await
        .expect("submit");
    assert_eq!(applied, Applied::Committed);

    let resp = post_messages(
        bridge,
        token,
        vec![
            env_msg(
                1,
                "task.claim",
                attempt.as_str(),
                json!({
                    "deviceId": device_id,
                    "agentRef": { "agentId": "boki-main", "profileRevision": "1" },
                    "executor": { "id": "pi" },
                }),
            ),
            env_msg(2, "task.started", attempt.as_str(), json!({})),
        ],
    )
    .await;
    for outcome in resp["outcomes"].as_array().expect("outcomes") {
        assert_eq!(outcome["outcome"], "accepted", "unexpected outcome: {resp}");
    }
    (run, attempt)
}

fn process_listening_tcp_ports() -> usize {
    let pid = std::process::id().to_string();
    let output = Command::new("lsof")
        .args(["-nP", "-a", "-p", &pid, "-iTCP", "-sTCP:LISTEN"])
        .output();
    match output {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .lines()
            .skip(1)
            .filter(|l| !l.trim().is_empty())
            .count(),
        Err(_) => 0,
    }
}

static TCP_PORT_TEST_GUARD: std::sync::OnceLock<tokio::sync::Mutex<()>> =
    std::sync::OnceLock::new();

async fn lock_tcp_port_test() -> tokio::sync::MutexGuard<'static, ()> {
    TCP_PORT_TEST_GUARD
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_to_end_inproc_live_approval_coalesce_and_remote_revocation() {
    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize tempdir");
    let tenant = TenantId::new("tenant-boki").expect("tenant");
    let config = PersonalHostConfig::new(root, "boki-desktop", tenant);
    let (sign_key, host_keys) = generate_host_keys();
    let bridge = Arc::new(
        PersonalHostBridge::open(
            config,
            host_keys,
            sign_key,
            Box::new(MemorySecrets::default()),
        )
        .expect("open bridge"),
    );

    // 1. Desktop in-process Personal Host opens ZERO TCP listener ports while Mobile Remote is off.
    assert_eq!(bridge.identity_origin(), IN_PROCESS_ORIGIN);
    assert_eq!(bridge.listening_port_count(), 0);
    #[cfg(target_os = "macos")]
    assert_eq!(
        process_listening_tcp_ports(),
        0,
        "Personal Host must bind zero TCP sockets while Mobile Remote is off"
    );

    let (device_id, token) = pair_test_device(&bridge).await;
    let (run, attempt) = offer_and_start_run(&bridge, "e2e-run", &device_id, &token).await;
    bridge.remote_handler().set_active_run(Some(run.clone()));

    // 2. Two distinct client RequestKeys coalesced by real `byok_bot_collaboration::rules::decide_once`
    //    settle to the SAME `Reply::Turn(TurnId)` and keep BOTH `MessageKey` bubbles visible.
    let now_bot = 1_000_u64;
    let create = BotCommand::CreateBot {
        bot: BotId::new("boki").expect("bot"),
        main: ThreadId::new("main").expect("thread"),
        title: Title::new("Boki").expect("title"),
    };
    let BotDecision::Commit {
        rows: created_rows, ..
    } = bot_decide(create, now_bot).expect("create bot")
    else {
        panic!("expected commit")
    };
    let (BotRow::Bot(bot), BotRow::Thread(main_thread)) = (&created_rows[0], &created_rows[1])
    else {
        panic!("unexpected rows")
    };
    let coalesce = Coalesce::new(10_000, 2, 1024, 32_768).expect("coalesce");
    // Start an initial turn so the thread is busy; subsequent queued messages open a coalesce window.
    let (d0, r0) = decide_send_once(
        bot,
        main_thread,
        None,
        BotTurnId::new("turn-busy-0").expect("turn0"),
        "req-0",
        "dig-0",
        None,
        "m0",
        "Busy turn",
        Some(&coalesce),
        now_bot + 1,
    )
    .expect("send 0");
    assert!(matches!(r0, BotReply::Turn(_)));
    let BotDecision::Commit { rows: rows0, .. } = d0 else {
        panic!("expected commit")
    };
    let busy_thread = rows0
        .iter()
        .find_map(|r| match r {
            BotRow::Thread(t) => Some(t.clone()),
            _ => None,
        })
        .expect("busy thread");

    let (d1, r1) = decide_send_once(
        bot,
        &busy_thread,
        None,
        BotTurnId::new("turn-shared-1").expect("turn"),
        "req-1",
        "dig-1",
        None,
        "m1",
        "First message",
        Some(&coalesce),
        now_bot + 10,
    )
    .expect("send 1");
    let BotReply::Turn(turn1) = r1 else {
        panic!("expected Reply::Turn");
    };
    let BotDecision::Commit { rows: rows1, .. } = d1 else {
        panic!("expected commit");
    };
    let thread_after_1 = rows1
        .iter()
        .find_map(|r| match r {
            BotRow::Thread(t) => Some(t.clone()),
            _ => None,
        })
        .expect("thread1");
    let turn_after_1 = rows1
        .iter()
        .find_map(|r| match r {
            BotRow::Turn(t) => Some(t.clone()),
            _ => None,
        })
        .expect("turn1");
    let (_d2, r2) = decide_send_once(
        bot,
        &thread_after_1,
        Some(&turn_after_1),
        BotTurnId::new("turn-candidate-2").expect("turn2"),
        "req-2",
        "dig-2",
        None,
        "m2",
        "Second message",
        Some(&coalesce),
        now_bot + 20,
    )
    .expect("send 2");
    let BotReply::Turn(turn2) = r2 else {
        panic!("expected Reply::Turn");
    };
    assert_eq!(
        turn1, turn2,
        "second message must coalesce into first TurnId"
    );

    let mut ui_state = BokiState::default();
    let (uk1, um1) = ui_state
        .send_owner_message("thread-main", "First message", now_bot + 10, false)
        .expect("ui send 1");
    let (uk2, um2) = ui_state
        .send_owner_message("thread-main", "Second message", now_bot + 20, false)
        .expect("ui send 2");
    let shared_turn = TurnId::new(turn1.as_str().to_owned());
    assert!(ui_state.apply_receipt(HostReceipt {
        request_key: uk1,
        reply: ReceiptReply::Turn(shared_turn.clone()),
    }));
    assert!(ui_state.apply_receipt(HostReceipt {
        request_key: uk2,
        reply: ReceiptReply::Turn(shared_turn.clone()),
    }));
    let b1 = ui_state.messages.iter().find(|m| m.key == um1).expect("b1");
    let b2 = ui_state.messages.iter().find(|m| m.key == um2).expect("b2");
    assert_eq!(b1.author, MessageAuthor::Owner);
    assert_eq!(b2.author, MessageAuthor::Owner);
    assert_eq!(b1.turn_id.as_ref(), Some(&shared_turn));
    assert_eq!(b2.turn_id.as_ref(), Some(&shared_turn));
    assert!(b2.coalesced);

    // 3. `Live` progress replay on reconnect (no duplicate `seq`).
    let mut watch1 = bridge.watch_run(&run).await.expect("watch").expect("some");
    assert!(matches!(
        watch1.next().await.expect("seen"),
        Some(Seen::Run(_))
    ));
    let resp = post_messages(
        &bridge,
        &token,
        vec![env_msg(
            3,
            "task.progress",
            attempt.as_str(),
            json!({ "seq": 1, "events": [{ "type": "progress", "text": "step-one" }] }),
        )],
    )
    .await;
    assert_eq!(resp["outcomes"][0]["outcome"], "accepted", "{resp}");
    assert!(matches!(
        watch1.next().await.expect("s1"),
        Some(Seen::Step(_))
    ));
    drop(watch1);

    let mut watch2 = bridge.watch_run(&run).await.expect("watch2").expect("some");
    assert!(matches!(
        watch2.next().await.expect("run"),
        Some(Seen::Run(_))
    ));
    let replayed = watch2.next().await.expect("replayed");
    assert!(matches!(replayed, Some(Seen::Step(step)) if step_seq(&step) == 1));
    let resp = post_messages(
        &bridge,
        &token,
        vec![env_msg(
            4,
            "task.progress",
            attempt.as_str(),
            json!({ "seq": 2, "events": [{ "type": "progress", "text": "step-two" }] }),
        )],
    )
    .await;
    assert_eq!(resp["outcomes"][0]["outcome"], "accepted", "{resp}");
    let live_next = watch2.next().await.expect("live_next");
    assert!(matches!(live_next, Some(Seen::Step(step)) if step_seq(&step) == 2));

    // 4. Desktop `ToolGate` head approval (`PendingApproval` -> `decide_approval` -> `task.approve`).
    let resp = post_messages(
        &bridge,
        &token,
        vec![env_msg(
            5,
            "task.await_approval",
            attempt.as_str(),
            json!({ "approvalId": "appr-gate-1", "summary": "calendar.create_event" }),
        )],
    )
    .await;
    assert_eq!(resp["outcomes"][0]["outcome"], "accepted", "{resp}");
    let pending = bridge
        .pending_approval(&run)
        .await
        .expect("pending")
        .expect("some pending");
    assert_eq!(pending.approval_id.as_str(), "appr-gate-1");
    let decided = bridge
        .decide_approval(
            &attempt,
            "appr-gate-1",
            ApprovalVerdict::Approve,
            bridge.app().environment.now(),
        )
        .await
        .expect("decide");
    assert_eq!(decided, Applied::Committed);
    let events = poll_events_inproc(&bridge, &token, 0).await;
    assert!(
        events.to_string().contains("\"task.approve\""),
        "expected task.approve event, got {events}"
    );

    // 5. Mobile `PhoneSession` over `boki-remote` pairing, approving, and mid-flight revocation.
    let addr = bridge.enable_remote().await.expect("enable remote");
    assert_eq!(bridge.listening_port_count(), 1);
    let endpoint = RemoteEndpoint::LoopbackWs { port: addr.port() };
    let pairing = bridge
        .start_pairing("https://boki-tunnel.example")
        .expect("start pairing");
    let qr = QrPayload::decode(&pairing.qr_uri).expect("decode qr");
    let phone_keys = generate_phone_keys();
    let paired = pair_with_host(
        &endpoint,
        &qr,
        &phone_keys,
        "Owner iPhone",
        bridge.app().environment.now(),
    )
    .await
    .expect("pair phone");
    let phone_id = phone_keys.id().to_string();
    let mut phone = PhoneClient::connect(&endpoint, &paired, Arc::clone(&phone_keys), false)
        .await
        .expect("connect phone");

    // Submit a second ToolGate head approval and approve it from the paired phone.
    let resp = post_messages(
        &bridge,
        &token,
        vec![env_msg(
            6,
            "task.await_approval",
            attempt.as_str(),
            json!({ "approvalId": "appr-mob-1", "summary": "gateway.read" }),
        )],
    )
    .await;
    assert_eq!(resp["outcomes"][0]["outcome"], "accepted", "{resp}");

    let approve_res = phone
        .call(
            "activity.approve",
            json!({ "attemptId": attempt.as_str(), "approvalId": "appr-mob-1" }),
        )
        .await
        .expect("phone approve");
    assert_eq!(approve_res["ok"], true, "{approve_res}");
    assert!(approve_res["result"].is_null(), "{approve_res}");
    assert!(bridge.pending_approval(&run).await.expect("p").is_none());

    // Mobile `thread.act` refusing non-Ask / AlwaysAllow payloads.
    let forbidden = phone
        .call(
            "thread.act",
            json!({ "itemKey": "w1", "action": "alwaysAllow" }),
        )
        .await;
    assert!(
        forbidden.is_err() || forbidden.as_ref().is_ok_and(|v| v["ok"] == false),
        "AlwaysAllow from mobile must be rejected: {forbidden:?}"
    );

    // Submit a third head approval and race an in-flight phone write against Desktop revocation.
    let resp = post_messages(
        &bridge,
        &token,
        vec![env_msg(
            7,
            "task.await_approval",
            attempt.as_str(),
            json!({ "approvalId": "appr-race-2", "summary": "gateway.write" }),
        )],
    )
    .await;
    assert_eq!(resp["outcomes"][0]["outcome"], "accepted", "{resp}");

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let entered_hook = Arc::clone(&entered);
    let release_hook = Arc::clone(&release);
    bridge
        .remote_handler()
        .set_approval_hook(Some(Arc::new(move || {
            let entered = Arc::clone(&entered_hook);
            let release = Arc::clone(&release_hook);
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
            })
        })));

    let revoke_bridge = Arc::clone(&bridge);
    let revoke_phone_id = phone_id.clone();
    let release_for_revoke = Arc::clone(&release);
    let revoke_task = tokio::spawn(async move {
        entered.notified().await;
        // Start revocation while the in-flight approval write is held inside the coordinator fence.
        let releaser = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            release_for_revoke.notify_one();
        });
        let rec = revoke_bridge
            .revoke_phone(&revoke_phone_id)
            .await
            .expect("revoke phone");
        releaser.await.expect("releaser join");
        rec
    });

    // Trigger in-flight write while Desktop revokes; either the held write finishes before revoke
    // returns or is rejected after revoke — either way, subsequent calls MUST be blocked.
    let _in_flight = tokio::time::timeout(
        Duration::from_secs(5),
        phone.call(
            "activity.approve",
            json!({ "attemptId": attempt.as_str(), "approvalId": "appr-race-2" }),
        ),
    )
    .await
    .expect("in-flight timeout");
    bridge.remote_handler().set_approval_hook(None);
    let revoked_rec = tokio::time::timeout(Duration::from_secs(5), revoke_task)
        .await
        .expect("revoke timeout")
        .expect("revoke join");
    assert_eq!(revoked_rec.phone_id, phone_id);
    assert!(revocations_path(bridge.storage_root()).exists());

    // Submit a fourth head approval if appr-race-2 committed, or leave appr-race-2 waiting.
    let (next_approval_id, next_seq) = if bridge.pending_approval(&run).await.expect("p").is_none()
    {
        ("appr-after-revoke", 8u8)
    } else {
        ("appr-race-2", 0u8)
    };
    if next_seq > 0 {
        let resp = post_messages(
            &bridge,
            &token,
            vec![env_msg(
                next_seq,
                "task.await_approval",
                attempt.as_str(),
                json!({ "approvalId": next_approval_id, "summary": "blocked" }),
            )],
        )
        .await;
        assert_eq!(resp["outcomes"][0]["outcome"], "accepted", "{resp}");
    }
    let blocked = tokio::time::timeout(
        Duration::from_secs(5),
        phone.call(
            "activity.approve",
            json!({ "attemptId": attempt.as_str(), "approvalId": next_approval_id }),
        ),
    )
    .await
    .expect("blocked call timeout");
    assert!(
        blocked.is_err() || blocked.as_ref().is_ok_and(|v| v["ok"] == false),
        "revoked phone must never commit approvals after revocation: {blocked:?}"
    );
    assert_eq!(
        bridge
            .pending_approval(&run)
            .await
            .expect("pending")
            .expect("still waiting")
            .approval_id
            .as_str(),
        next_approval_id
    );

    bridge.disable_remote().await;
    assert_eq!(bridge.listening_port_count(), 0);
}

struct CloudflaredGuard(std::process::Child);

impl Drop for CloudflaredGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_quick_tunnel(local_port: u16) -> (CloudflaredGuard, String) {
    use std::io::{BufRead as _, BufReader};
    use std::process::Stdio;
    use std::sync::mpsc;

    let mut child = Command::new("/opt/homebrew/bin/cloudflared")
        .args([
            "tunnel",
            "--no-autoupdate",
            "--url",
            &format!("http://127.0.0.1:{local_port}"),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cloudflared");
    let stderr = child.stderr.take().expect("cloudflared stderr");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut published_url = None;
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if published_url.is_none()
                && let Some(start) = line.find("https://")
            {
                let tail = &line[start..];
                let end = tail
                    .find(|c: char| c.is_whitespace() || c == '|')
                    .unwrap_or(tail.len());
                let candidate = &tail[..end];
                if candidate.contains(".trycloudflare.com") {
                    published_url = Some(candidate.to_owned());
                }
            }
            if let Some(ref url) = published_url
                && line.contains("Registered tunnel connection")
            {
                let _ = tx.send(url.clone());
                break;
            }
        }
    });
    let url = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("cloudflared did not publish and register a trycloudflare.com URL in 30s");
    // Give Cloudflare edge DNS propagation a moment before the first lookup so macOS does not
    // negative-cache the freshly minted quick-tunnel hostname.
    std::thread::sleep(Duration::from_secs(4));
    (CloudflaredGuard(child), url)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_tunnel_p4_round_trip_when_configured() {
    let run_cf = std::env::var("BOKI_RUN_CLOUDFLARED_E2E").as_deref() == Ok("1");
    let ext_url = std::env::var("BOKI_TEST_LIVE_TUNNEL_URL").ok();
    if !run_cf && ext_url.is_none() {
        return;
    }
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize tempdir");
    let tenant = TenantId::new("tenant-boki-tunnel").expect("tenant");
    let config = PersonalHostConfig::new(root, "boki-desktop", tenant);
    let (sign_key, host_keys) = generate_host_keys();
    let bridge = Arc::new(
        PersonalHostBridge::open(
            config,
            host_keys,
            sign_key,
            Box::new(MemorySecrets::default()),
        )
        .expect("open bridge"),
    );
    let (device_id, token) = pair_test_device(&bridge).await;
    let (run, attempt) = offer_and_start_run(&bridge, "run-tunnel-p4", &device_id, &token).await;
    bridge.remote_handler().set_active_run(Some(run.clone()));
    let resp = post_messages(
        &bridge,
        &token,
        vec![env_msg(
            5,
            "task.await_approval",
            attempt.as_str(),
            json!({ "approvalId": "appr-tunnel-1", "summary": "tunnel.tool" }),
        )],
    )
    .await;
    assert_eq!(resp["outcomes"][0]["outcome"], "accepted", "{resp}");

    let addr = bridge.enable_remote().await.expect("enable remote");
    let (_cf_guard, tunnel_url) = match ext_url {
        Some(url) => (None, url),
        None => {
            let (guard, url) = spawn_quick_tunnel(addr.port());
            (Some(guard), url)
        }
    };
    eprintln!(
        "P4 live tunnel URL: {tunnel_url} -> 127.0.0.1:{}",
        addr.port()
    );

    let endpoint = RemoteEndpoint::from_wss_url(&tunnel_url).expect("valid wss tunnel URL");
    let pairing = bridge.start_pairing(&tunnel_url).expect("start pairing");
    let qr = QrPayload::decode(&pairing.qr_uri).expect("decode qr");
    let phone_keys = generate_phone_keys();

    // Quick tunnels need a few seconds for edge DNS/TLS propagation before the first POST lands.
    let pair_start = std::time::Instant::now();
    let deadline = pair_start + Duration::from_secs(30);
    let paired = loop {
        match pair_with_host(
            &endpoint,
            &qr,
            &phone_keys,
            "Tunnel P4 Phone",
            bridge.app().environment.now(),
        )
        .await
        {
            Ok(p) => break p,
            Err(err) if std::time::Instant::now() < deadline => {
                eprintln!("waiting for tunnel propagation: {err}");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            Err(err) => panic!("pair over live HTTPS tunnel failed: {err}"),
        }
    };
    eprintln!("pair RTT: {}ms", pair_start.elapsed().as_millis());

    let phone_id = phone_keys.id().to_string();
    let connect_start = std::time::Instant::now();
    let mut phone = PhoneClient::connect(&endpoint, &paired, Arc::clone(&phone_keys), false)
        .await
        .expect("connect over live WSS tunnel");
    eprintln!(
        "WSS + direct_channel handshake: {}ms",
        connect_start.elapsed().as_millis()
    );

    let rpc_start = std::time::Instant::now();
    let status = phone.call("status", json!({})).await.expect("status");
    assert_eq!(status["ok"], true, "{status}");
    eprintln!(
        "encrypted RPC `status` RTT: {}ms",
        rpc_start.elapsed().as_millis()
    );

    let approve_start = std::time::Instant::now();
    let approve = phone
        .call(
            "activity.approve",
            json!({ "attemptId": attempt.as_str(), "approvalId": "appr-tunnel-1" }),
        )
        .await
        .expect("activity.approve");
    assert_eq!(approve["ok"], true, "{approve}");
    assert!(approve["result"].is_null(), "{approve}");
    assert!(bridge.pending_approval(&run).await.expect("p").is_none());
    eprintln!(
        "encrypted RPC `activity.approve` RTT: {}ms",
        approve_start.elapsed().as_millis()
    );

    let forbid = phone
        .call(
            "thread.act",
            json!({ "itemKey": "w1", "action": "alwaysAllow" }),
        )
        .await
        .expect("thread.act response");
    assert_eq!(forbid["ok"], false, "{forbid}");

    let revoke_start = std::time::Instant::now();
    bridge.revoke_phone(&phone_id).await.expect("revoke phone");
    let inbound = tokio::time::timeout(Duration::from_secs(5), phone.next_inbound())
        .await
        .expect("revocation timeout")
        .expect("revocation frame");
    assert!(
        matches!(inbound, boki_remote::PhoneInbound::Revoked { .. }),
        "expected signed RevocationNotice over WSS tunnel, got {inbound:?}"
    );
    eprintln!(
        "revocation push over WSS: {}ms",
        revoke_start.elapsed().as_millis()
    );
    bridge.disable_remote().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn phone_connection_exercises_full_bootstrap_workspace_schemas() {
    use boki_remote::{connect_managed, generate_phone_keypair};
    let _guard = lock_tcp_port_test().await;

    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize tempdir");
    let tenant = TenantId::new("tenant-boki-ws").expect("tenant");
    let config = PersonalHostConfig::new(root, "boki-desktop", tenant);
    let (sign_key, host_keys) = generate_host_keys();
    let bridge = Arc::new(
        PersonalHostBridge::open(
            config,
            host_keys,
            sign_key,
            Box::new(MemorySecrets::default()),
        )
        .expect("open bridge"),
    );
    bridge
        .bootstrap_default_workspace()
        .await
        .expect("bootstrap workspace");

    let addr = bridge.enable_remote().await.expect("enable remote");
    let pairing = bridge
        .start_pairing("https://boki-ws.example")
        .expect("start pairing");
    let qr = QrPayload::decode(&pairing.qr_uri).expect("decode qr");
    let endpoint = RemoteEndpoint::LoopbackWs { port: addr.port() };
    let (_sk, phone_keys) = generate_phone_keypair();
    let paired = pair_with_host(
        &endpoint,
        &qr,
        &phone_keys,
        "Workspace Phone",
        boki_remote::now_unix_ms(),
    )
    .await
    .expect("pair");
    let (conn, _rx) = connect_managed(&endpoint, &paired, Arc::clone(&phone_keys), true)
        .await
        .expect("connect managed");

    let status = conn.call("status", json!({})).await.expect("status");
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["result"]["state"], "running", "{status}");

    let board = conn
        .call("board.view", json!({ "threadId": "thread-main" }))
        .await
        .expect("board.view");
    assert_eq!(board["ok"], true, "{board}");
    assert_eq!(board["result"]["thread"]["threadId"], "thread-main");

    let cards = conn
        .call("activity.cards", json!({}))
        .await
        .expect("activity.cards");
    assert_eq!(cards["ok"], true, "{cards}");
    let arr = cards["result"].as_array().expect("cards array");
    assert_eq!(arr.len(), 1, "{cards}");
    assert_eq!(
        arr[0]["approvals"]["items"][0]["approvalId"], "appr-1",
        "{cards}"
    );

    // Idempotent retry returns the exact same TurnId; once busy, queued messages coalesce.
    let send1 = conn
        .call(
            "thread.send",
            json!({ "threadId": "thread-main", "requestKey": "rk-1", "text": "First" }),
        )
        .await
        .expect("send1");
    assert_eq!(send1["ok"], true, "{send1}");
    let turn1 = send1["result"]["turnId"]
        .as_str()
        .expect("turn1")
        .to_owned();
    let retry1 = conn
        .call(
            "thread.send",
            json!({ "threadId": "thread-main", "requestKey": "rk-1", "text": "First" }),
        )
        .await
        .expect("retry1");
    assert_eq!(retry1["result"]["turnId"].as_str(), Some(turn1.as_str()));
    let send2 = conn
        .call(
            "thread.send",
            json!({ "threadId": "thread-main", "requestKey": "rk-2", "text": "Second" }),
        )
        .await
        .expect("send2");
    assert_eq!(send2["ok"], true, "{send2}");
    let turn2 = send2["result"]["turnId"]
        .as_str()
        .expect("turn2")
        .to_owned();
    let send3 = conn
        .call(
            "thread.send",
            json!({ "threadId": "thread-main", "requestKey": "rk-3", "text": "Third" }),
        )
        .await
        .expect("send3");
    assert_eq!(send3["result"]["turnId"].as_str(), Some(turn2.as_str()));

    let approve = conn
        .call(
            "activity.approve",
            json!({ "attemptId": "run-main-101.1", "approvalId": "appr-1" }),
        )
        .await
        .expect("approve");
    assert_eq!(approve["ok"], true, "{approve}");
    assert!(approve["result"].is_null(), "{approve}");
    let run = RunId::new("run-main-101").expect("run");
    assert!(bridge.pending_approval(&run).await.expect("p").is_none());

    let cancel = conn
        .call("thread.cancel", json!({ "turnId": turn1 }))
        .await
        .expect("cancel");
    assert_eq!(cancel["ok"], true, "{cancel}");

    conn.close();
    bridge.disable_remote().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_p5_relay_blank_url_direct_hot_swap_supersede_and_revocation() {
    let _guard = lock_tcp_port_test().await;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use boki_relay::{HostReady, RelayServer, sign_host_hello};
    use boki_remote::{
        ActiveTransportRoute, CLOSE_CODE_SUPERSEDED, DirectRoute, LanDirectConfig,
        PhoneConnectionOptions, PhoneInbound, RelayConnectionState, RouteKind,
        connect_managed_with_options, generate_phone_keypair, now_unix_ms, relay_room_urls,
        resolve_pairing_endpoint,
    };
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    let relay = RelayServer::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind relay");
    let relay_base = format!("http://127.0.0.1:{}", relay.local_addr().port());

    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize tempdir");
    let tenant = TenantId::new("tenant-boki-p5").expect("tenant");
    let (sign_key, host_keys) = generate_host_keys();
    let host_key_id = host_keys.identity().id().to_string();
    let bridge = Arc::new(
        PersonalHostBridge::open(
            PersonalHostConfig::new(root, "boki-desktop", tenant),
            Arc::clone(&host_keys),
            sign_key.clone(),
            Box::new(MemorySecrets::default()),
        )
        .expect("open bridge"),
    );
    bridge
        .bootstrap_default_workspace()
        .await
        .expect("bootstrap workspace");

    // Outbound Relay opens ZERO listening TCP ports.
    let mut relay_rx = bridge
        .enable_relay(&relay_base, true)
        .await
        .expect("enable relay");
    let room_url = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let RelayConnectionState::Connected { room_url } = relay_rx.borrow().clone() {
                return room_url;
            }
            relay_rx.changed().await.expect("relay state");
        }
    })
    .await
    .expect("relay connected");
    assert_eq!(bridge.listening_port_count(), 0);
    assert_eq!(
        room_url,
        format!("{relay_base}/relay/v1/room/{host_key_id}")
    );

    // Enable opt-in LAN/Tailnet Direct listener (opens 1 WS-only TCP port).
    let direct_addr = bridge
        .enable_lan_direct(LanDirectConfig {
            enabled: true,
            preferred_port: 0,
            manual_tailnet_addr: Some("100.64.10.9:49152".to_owned()),
        })
        .await
        .expect("enable lan direct")
        .expect("bound direct addr");
    assert_eq!(bridge.listening_port_count(), 1);

    // Mint HTTPS Relay QR (byok-wire enforces https:// in QR URIs), verify blank tunnel URL
    // auto-resolves to the QR's embedded room URL, and pair over the local RelayServer.
    let qr_room_url = format!("https://relay.example/relay/v1/room/{host_key_id}");
    let pairing = bridge.start_pairing(&qr_room_url).expect("start pairing");
    let qr = QrPayload::decode(&pairing.qr_uri).expect("decode qr");
    assert_eq!(
        resolve_pairing_endpoint("", &qr, false).expect("blank url endpoint"),
        boki_remote::RemoteEndpoint::from_wss_url(&qr_room_url).expect("wss endpoint")
    );
    let endpoint = resolve_pairing_endpoint(&room_url, &qr, true).expect("loopback relay endpoint");
    let (_phone_sk, phone_keys) = generate_phone_keypair();
    let paired = pair_with_host(&endpoint, &qr, &phone_keys, "P5 Phone", now_unix_ms())
        .await
        .expect("pair over relay");

    // Clear initial route push so connection starts on Relay before testing hot-swap.
    bridge.remote_service().push_direct_routes(Vec::new());
    let (conn, mut rx) = connect_managed_with_options(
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
    .expect("connect managed over relay");
    let mut route_rx = conn.subscribe_route();
    assert_eq!(conn.active_route(), ActiveTransportRoute::TunnelOrRelay);

    // RPC approve + message over Relay.
    let approve = conn
        .call(
            "activity.approve",
            json!({ "attemptId": "run-main-101.1", "approvalId": "appr-1" }),
        )
        .await
        .expect("approve over relay");
    assert_eq!(approve["ok"], true, "{approve}");
    let send = conn
        .call(
            "thread.send",
            json!({ "threadId": "thread-main", "requestKey": "rk-p5-1", "text": "Hello over P5" }),
        )
        .await
        .expect("send over relay");
    assert_eq!(send["ok"], true, "{send}");

    // Hot-swap to Direct route once idle.
    let direct_sock = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), direct_addr.port());
    bridge
        .remote_service()
        .push_direct_routes(vec![DirectRoute {
            addr: direct_sock.to_string(),
            kind: RouteKind::Tailnet,
        }]);
    tokio::time::timeout(Duration::from_secs(2), async {
        while *route_rx.borrow() != ActiveTransportRoute::TailnetDirect(direct_sock) {
            route_rx.changed().await.expect("route swap");
        }
    })
    .await
    .expect("hot-swap to TailnetDirect");
    let status = conn
        .call("status", json!({}))
        .await
        .expect("status on direct");
    assert_eq!(status["ok"], true, "{status}");

    // Simulate a competing Host superseding our Host WS -> 4000 standby, zero auto-reconnect.
    let (host_ws, _) = relay_room_urls(&relay_base, &host_key_id, true).expect("host ws url");
    let (mut other_host, _) = tokio_tungstenite::connect_async(&host_ws)
        .await
        .expect("connect competing host");
    let other_hello = sign_host_hello(
        &sign_key.to_bytes(),
        &host_keys.identity().kem_key().to_bytes(),
        "other-desktop-2",
        now_unix_ms(),
    )
    .expect("sign competing hello");
    other_host
        .send(WsMessage::Text(
            serde_json::to_string(&other_hello).expect("ser").into(),
        ))
        .await
        .expect("send competing hello");
    let ready_text = tokio::time::timeout(Duration::from_secs(2), other_host.next())
        .await
        .expect("ready timeout")
        .expect("ready item")
        .expect("ready ok")
        .into_text()
        .expect("ready text");
    let ready: HostReady = serde_json::from_str(ready_text.as_str()).expect("decode ready");
    assert!(ready.superseded_previous);

    tokio::time::timeout(Duration::from_secs(2), async {
        while *relay_rx.borrow() != RelayConnectionState::Superseded {
            relay_rx.changed().await.expect("superseded");
        }
    })
    .await
    .expect("enter Superseded standby");
    assert!(
        tokio::time::timeout(Duration::from_millis(500), other_host.next())
            .await
            .is_err(),
        "Superseded standby must not auto-reconnect"
    );

    // Explicit resume_relay() reclaims the room and closes competing Host with 4000.
    bridge.resume_relay().expect("resume relay");
    tokio::time::timeout(Duration::from_secs(3), async {
        while !matches!(*relay_rx.borrow(), RelayConnectionState::Connected { .. }) {
            relay_rx.changed().await.expect("reconnected");
        }
    })
    .await
    .expect("relay resumed");
    match tokio::time::timeout(Duration::from_secs(2), other_host.next())
        .await
        .expect("close timeout")
        .expect("close item")
        .expect("close ok")
    {
        WsMessage::Close(Some(frame)) => assert_eq!(u16::from(frame.code), CLOSE_CODE_SUPERSEDED),
        other => panic!("expected close 4000, got {other:?}"),
    }

    // Revocation propagates as a signed RevocationNotice over the active connection.
    bridge
        .revoke_phone(&phone_keys.id().to_string())
        .await
        .expect("revoke phone");
    let mut saw_revoked = false;
    for _ in 0..8 {
        if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await
            && matches!(msg, PhoneInbound::Revoked { .. })
        {
            saw_revoked = true;
            break;
        }
    }
    assert!(saw_revoked, "expected PhoneInbound::Revoked");

    conn.close();
    bridge.disable_remote().await;
    assert_eq!(bridge.listening_port_count(), 0);
    relay.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn desktop_restart_preserves_host_identity_phones_revocation_and_device_state() {
    let _guard = lock_tcp_port_test().await;
    use boki_app::bridge::{FileSecrets, SharedSecrets, load_or_generate_host_keys};
    use boki_app::store::ProviderKeyState;
    use boki_remote::{ClientError, generate_phone_keypair, now_unix_ms, phones_path};
    use byok_device::plugins::{MCP_SCHEMA_1_1_0, PLUGIN_SCHEMA_1_1_0};

    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize tempdir");
    let secrets_dir = root.join("secrets");

    let ext_skill = root.join("ext-skill");
    std::fs::create_dir_all(&ext_skill).expect("ext skill dir");
    std::fs::write(
        ext_skill.join("SKILL.md"),
        "---\nname: daily-notes\ndescription: Summarize daily notes\n---\n\n# daily-notes\n",
    )
    .expect("write skill");

    let plugin_dir = root.join("sample-plugin-src");
    std::fs::create_dir_all(plugin_dir.join("skills/hello")).expect("plugin skill dir");
    std::fs::write(
        plugin_dir.join("plugin.json"),
        json!({
            "$schema": PLUGIN_SCHEMA_1_1_0,
            "name": "sample-plugin",
            "version": "1.1.0",
            "description": "Restart durability plugin",
        })
        .to_string(),
    )
    .expect("write plugin.json");
    std::fs::write(
        plugin_dir.join("skills/hello/SKILL.md"),
        "---\nname: hello\ndescription: Hello plugin skill\n---\n\n# hello\n",
    )
    .expect("write plugin skill");
    std::fs::write(
        plugin_dir.join("mcp.json"),
        json!({
            "$schema": MCP_SCHEMA_1_1_0,
            "mcpServers": {
                "plugin-docs": {
                    "type": "streamable-http",
                    "url": "https://plugin-docs.example/mcp"
                }
            }
        })
        .to_string(),
    )
    .expect("write mcp.json");

    let open_bridge = || {
        let file_secrets = Arc::new(FileSecrets::open(&secrets_dir).expect("open FileSecrets"));
        let shared = SharedSecrets::new(file_secrets);
        let (sign_key, host_keys) = load_or_generate_host_keys(&shared).expect("load host keys");
        let host_key_id = host_keys.identity().id().to_string();
        let tenant = TenantId::new("tenant-boki-restart").expect("tenant");
        let bridge = PersonalHostBridge::open(
            PersonalHostConfig::new(root.clone(), "boki-desktop", tenant),
            host_keys,
            sign_key,
            Box::new(shared),
        )
        .expect("open bridge");
        (bridge, host_key_id)
    };

    let (bridge, host_id_1) = open_bridge();
    bridge
        .bootstrap_default_workspace()
        .await
        .expect("bootstrap workspace");

    let provider_secret = "sk-boki-restart-never-expose-741";
    bridge
        .save_provider(
            "openai-main",
            "https://api.openai.com/v1",
            "gpt-4.1",
            provider_secret,
        )
        .expect("save provider");
    bridge
        .pin_skill("daily-notes", &ext_skill)
        .expect("pin skill");
    bridge
        .install_plugin(&plugin_dir)
        .expect("install plugin 1.1.0");
    bridge
        .add_remote_mcp("docs", "https://mcp.example/mcp", Some("mcp-secret-951"))
        .expect("add remote mcp");
    bridge
        .allow_mcp_tool("https://mcp.example/mcp", "search_docs")
        .expect("allow mcp tool");

    let addr1 = bridge.enable_remote().await.expect("enable remote 1");
    let endpoint1 = RemoteEndpoint::LoopbackWs { port: addr1.port() };

    // Pair two phones: one remains paired across restart, one is revoked before restart.
    let (_kept_sk, kept_keys) = generate_phone_keypair();
    let kept_id = kept_keys.id().to_string();
    let pairing1 = bridge
        .start_pairing("https://my-boki.example")
        .expect("pairing 1");
    let qr1 = QrPayload::decode(&pairing1.qr_uri).expect("qr 1");
    let kept_paired = pair_with_host(&endpoint1, &qr1, &kept_keys, "Kept Phone", now_unix_ms())
        .await
        .expect("pair kept phone");

    let (_revoked_sk, revoked_keys) = generate_phone_keypair();
    let revoked_id = revoked_keys.id().to_string();
    let pairing2 = bridge
        .start_pairing("https://my-boki.example")
        .expect("pairing 2");
    let qr2 = QrPayload::decode(&pairing2.qr_uri).expect("qr 2");
    let revoked_paired = pair_with_host(
        &endpoint1,
        &qr2,
        &revoked_keys,
        "Revoked Phone",
        now_unix_ms(),
    )
    .await
    .expect("pair revoked phone");

    let phones_file = phones_path(&root);
    let phones_before_revoke =
        std::fs::read_to_string(&phones_file).expect("read phones.json before revoke");
    assert!(phones_before_revoke.contains(&kept_id));
    assert!(phones_before_revoke.contains(&revoked_id));

    bridge
        .revoke_phone(&revoked_id)
        .await
        .expect("revoke second phone");
    bridge.disable_remote().await;
    drop(bridge);

    // Simulate snapshot rollback by restoring the pre-revocation phones.json while leaving
    // `<root>/remote/revocations.json` intact.
    std::fs::write(&phones_file, &phones_before_revoke).expect("inject stale phones.json");

    let (reopened, host_id_2) = open_bridge();
    assert_eq!(host_id_2, host_id_1);

    // Stale revoked phone row is purged from both memory and disk immediately on open.
    assert_eq!(reopened.paired_phone_ids(), vec![kept_id.clone()]);
    let phones_after_reopen =
        std::fs::read_to_string(&phones_file).expect("read phones.json after reopen");
    assert!(phones_after_reopen.contains(&kept_id));
    assert!(!phones_after_reopen.contains(&revoked_id));

    let snap = reopened.snapshot().await.expect("snapshot after restart");
    let snap_debug = format!("{snap:?}");
    assert!(!snap_debug.contains(provider_secret));
    assert!(!snap_debug.contains("mcp-secret-951"));
    assert!(snap.providers.iter().any(|p| {
        p.name == "openai-main" && p.model == "gpt-4.1" && p.key_state == ProviderKeyState::Stored
    }));
    assert!(snap.skills.iter().any(|s| s.id == "daily-notes"));
    assert!(snap.skills.iter().any(|s| s.id == "hello"));
    assert!(
        snap.plugins
            .iter()
            .any(|p| p.name == "sample-plugin" && p.version == "1.1.0")
    );
    assert!(
        snap.mcp_servers
            .iter()
            .any(|s| s.name == "docs" && s.has_secret)
    );
    assert!(
        snap.mcp_allowlist
            .iter()
            .any(|e| { e.server_url == "https://mcp.example/mcp" && e.tool_name == "search_docs" })
    );

    // Re-enable listener: kept phone reconnects and calls `status` WITHOUT re-pairing;
    // revoked phone stays blocked with signed RevocationNotice.
    let addr2 = reopened.enable_remote().await.expect("enable remote 2");
    let endpoint2 = RemoteEndpoint::LoopbackWs { port: addr2.port() };

    let mut kept_client = PhoneClient::connect(&endpoint2, &kept_paired, kept_keys, true)
        .await
        .expect("reconnect kept phone without re-pairing");
    let status = kept_client
        .call("status", json!({}))
        .await
        .expect("status after restart");
    assert_eq!(status["ok"], true, "{status}");
    kept_client.close().await;

    let revoked_err = PhoneClient::connect(&endpoint2, &revoked_paired, revoked_keys, true)
        .await
        .expect_err("revoked phone must remain blocked after restart");
    assert!(
        matches!(revoked_err, ClientError::Revoked { .. }),
        "expected ClientError::Revoked, got {revoked_err:?}"
    );

    reopened.disable_remote().await;
}
