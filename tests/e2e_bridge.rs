//! End-to-end integration test proving all five real-backend requirements against
//! the pinned `byok-rust` and `boki-remote`:
//!
//! 1. Desktop in-process Personal Host (`0` TCP listener ports when Mobile Remote is off).
//! 2. 2-message coalesced `Reply::Turn` keeping both owner bubbles stable.
//! 3. `Live` progress replay on reconnect without duplicate `seq`.
//! 4. `ToolGate` head approval (`PendingApproval` -> `decide_approval` -> device `task.approve`).
//! 5. Mobile `PhoneSession` over `boki-remote` pairing, approving, refusing `AlwaysAllow` /
//!    non-Ask `thread.act`, and getting blocked mid-flight by Desktop `PhoneCommitCoordinator`
//!    revocation (`0600` snapshot-external `revocations.json`).

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

mod common;

use common::host::{
    TestOsRng, find_boki_worker_binary, find_pi_runtime_binary, generate_phone_keys,
    open_real_host, pi_runtime_manifest_entry, sha256_file_hex, until,
};

use boki_app::bridge::{
    MemorySecrets, PersonalHostBridge, PersonalHostConfig, RuntimeSource, decide_send_once,
};
use boki_app::store::{
    BokiState, HostReceipt, MessageAuthor, ProviderDraft, ReceiptReply, ThreadKind, ThreadStatus,
    ThreadSummary, TurnId,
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
use byok_remote::{PhoneClient, RemoteEndpoint, pair_with_host, revocations_path};
use byok_store::Applied;
use byok_wire::direct_channel::{HostKeys, QrPayload};
use byok_wire::hpke::P256PrivateKey;
use byok_wire::v10::{MessageType, Payload};
use bytes::Bytes;
use http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Notify;

fn generate_host_keys() -> (P256PrivateKey, Arc<HostKeys>) {
    let mut rng = TestOsRng;
    let sign = P256PrivateKey::generate(&mut rng);
    let kem = P256PrivateKey::generate(&mut rng);
    let keys = Arc::new(HostKeys::new(sign.clone(), kem).expect("host keys"));
    (sign, keys)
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
        "v": 10,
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

#[cfg(windows)]
fn process_listening_tcp_ports() -> usize {
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "$ErrorActionPreference='Stop'; @(Get-NetTCPConnection | Where-Object { $_.State -eq 'Listen' -and $_.OwningProcess -eq [int]$env:BOKI_TEST_PID }).Count"])
        .env("BOKI_TEST_PID", std::process::id().to_string())
        .output().expect("inspect TCP listeners");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse::<usize>()
        .unwrap()
}

#[cfg(unix)]
fn process_listening_tcp_ports() -> usize {
    let pid = std::process::id().to_string();
    let out = Command::new("lsof")
        .args(["-nP", "-a", "-p", &pid, "-iTCP", "-sTCP:LISTEN", "-Fn"])
        .output()
        .expect("inspect TCP listeners with lsof");
    // lsof exits 1 with no output when no descriptors match.
    if out.status.code() == Some(1) && out.stdout.is_empty() && out.stderr.is_empty() {
        return 0;
    }
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|line| line.starts_with('n'))
        .count()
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
    let config = PersonalHostConfig::new(root, "boki-desktop", tenant)
        .with_runtime_source(RuntimeSource::Disabled);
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

    let mut ui_state = BokiState {
        active_thread_id: "thread-main".into(),
        threads: vec![ThreadSummary {
            id: "thread-main".into(),
            title: "Main".into(),
            subtitle: "".into(),
            kind: ThreadKind::Main,
            status: ThreadStatus::Idle,
            needs_you_reason: None,
            review_seq: 0,
            unread: false,
            active_turn_id: None,
            runtime_label: "pi".into(),
            tool_gate_supported: true,
        }],
        ..BokiState::default()
    };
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
    assert_eq!(process_listening_tcp_ports(), 1);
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

    bridge.shutdown().await;
    assert_eq!(bridge.listening_port_count(), 0);
    assert_eq!(process_listening_tcp_ports(), 0);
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
    let config = PersonalHostConfig::new(root, "boki-desktop", tenant)
        .with_runtime_source(RuntimeSource::Disabled);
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
        matches!(inbound, byok_remote::PhoneInbound::Revoked { .. }),
        "expected signed RevocationNotice over WSS tunnel, got {inbound:?}"
    );
    eprintln!(
        "revocation push over WSS: {}ms",
        revoke_start.elapsed().as_millis()
    );
    bridge.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn phone_connection_exercises_full_bootstrap_workspace_schemas() {
    use byok_remote::{connect_managed, generate_phone_keypair};
    let _guard = lock_tcp_port_test().await;

    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize tempdir");
    let tenant = TenantId::new("tenant-boki-ws").expect("tenant");
    let config = PersonalHostConfig::new(root, "boki-desktop", tenant)
        .with_runtime_source(RuntimeSource::Candidates(vec![common::gated_candidate(
            "pi",
        )]))
        .with_fallback_selection(common::device_default_target("pi"));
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
    bridge.bootstrap_host().await.expect("bootstrap host");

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
        byok_remote::now_unix_ms(),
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

    // Clean SQLite boot has zero fake demo approvals.
    let empty_cards = conn
        .call("activity.cards", json!({}))
        .await
        .expect("activity.cards");
    assert_eq!(empty_cards["ok"], true, "{empty_cards}");
    assert_eq!(empty_cards["result"].as_array().expect("arr").len(), 0);

    // Send a gated turn through real SQLite `Turns` + `byok-device` ToolGate.
    let send1 = conn
        .call(
            "thread.send",
            json!({ "threadId": "thread-main", "requestKey": "rk-1", "text": "First [[gate]]" }),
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
            json!({ "threadId": "thread-main", "requestKey": "rk-1", "text": "First [[gate]]" }),
        )
        .await
        .expect("retry1");
    assert_eq!(retry1["result"]["turnId"].as_str(), Some(turn1.as_str()));

    let (attempt_id, approval_id) = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let cards = conn
                .call("activity.cards", json!({}))
                .await
                .expect("activity.cards");
            if let Some(arr) = cards["result"].as_array()
                && let Some(card) = arr.first()
                && let Some(attempt) = card["taskId"].as_str()
                && let Some(approval) = card["approvals"]["items"][0]["approvalId"].as_str()
            {
                return (attempt.to_owned(), approval.to_owned());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("real ToolGate approval card should arrive");

    // Once busy at ToolGate, queued messages coalesce into one TurnId.
    let send2 = conn
        .call(
            "thread.send",
            json!({ "threadId": "thread-main", "requestKey": "rk-2", "text": "Second [[hold]]" }),
        )
        .await
        .expect("send2");
    assert_eq!(send2["ok"], true, "{send2}");
    let turn2 = send2["result"]["turnId"]
        .as_str()
        .expect("turn2")
        .to_owned();
    assert_ne!(turn2, turn1);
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
            json!({ "attemptId": attempt_id, "approvalId": approval_id }),
        )
        .await
        .expect("approve");
    assert_eq!(approve["ok"], true, "{approve}");
    assert!(approve["result"].is_null(), "{approve}");

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if snap.pending_approvals.is_empty()
                && snap.messages.iter().any(|m| {
                    m.author_kind == "assistant" && m.text.contains("Gated turn completed.")
                })
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("approved turn should finish with assistant answer");

    let cancel = conn
        .call("thread.cancel", json!({ "turnId": turn2 }))
        .await
        .expect("cancel");
    assert_eq!(cancel["ok"], true, "{cancel}");

    conn.close();
    bridge.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_p5_relay_blank_url_direct_hot_swap_supersede_and_revocation() {
    let _guard = lock_tcp_port_test().await;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use boki_relay::RelayServer;
    use byok_relay_wire::{CLOSE_CODE_SUPERSEDED, HostReady, host_ws_url, sign_host_hello};
    use byok_remote::{
        ActiveTransportRoute, DirectRoute, LanDirectConfig, PhoneConnectionOptions, PhoneInbound,
        RelayConnectionState, RouteKind, connect_managed_with_options, generate_phone_keypair,
        now_unix_ms, resolve_pairing_endpoint,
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
            PersonalHostConfig::new(root, "boki-desktop", tenant)
                .with_runtime_source(RuntimeSource::Disabled),
            Arc::clone(&host_keys),
            sign_key.clone(),
            Box::new(MemorySecrets::default()),
        )
        .expect("open bridge"),
    );
    bridge.bootstrap_host().await.expect("bootstrap host");
    let (device_id, token) = pair_test_device(&bridge).await;
    let (p5_run, p5_attempt) = offer_and_start_run(&bridge, "run-p5-101", &device_id, &token).await;
    bridge.remote_handler().set_active_run(Some(p5_run));
    let await_resp = post_messages(
        &bridge,
        &token,
        vec![env_msg(
            5,
            "task.await_approval",
            p5_attempt.as_str(),
            json!({ "approvalId": "appr-p5-1", "summary": "p5.tool" }),
        )],
    )
    .await;
    assert_eq!(
        await_resp["outcomes"][0]["outcome"], "accepted",
        "{await_resp}"
    );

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
        byok_remote::RemoteEndpoint::from_wss_url(&qr_room_url).expect("wss endpoint")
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
            json!({ "attemptId": p5_attempt.as_str(), "approvalId": "appr-p5-1" }),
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
    let host_ws = host_ws_url(&relay_base, &host_key_id).expect("host ws url");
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
    bridge.shutdown().await;
    assert_eq!(bridge.listening_port_count(), 0);
    relay.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn desktop_restart_preserves_host_identity_phones_revocation_and_device_state() {
    let _guard = lock_tcp_port_test().await;
    use boki_app::bridge::{FileSecrets, SharedSecrets, load_or_generate_host_keys};
    use boki_app::store::ProviderKeyState;
    use byok_device::plugins::{MCP_SCHEMA_1_1_0, PLUGIN_SCHEMA_1_1_0};
    use byok_remote::{ClientError, generate_phone_keypair, now_unix_ms, phones_path};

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
            PersonalHostConfig::new(root.clone(), "boki-desktop", tenant)
                .with_runtime_source(RuntimeSource::Candidates(vec![common::gated_candidate(
                    "pi",
                )]))
                .with_fallback_selection(common::device_default_target("pi")),
            host_keys,
            sign_key,
            Box::new(shared),
        )
        .expect("open bridge");
        (bridge, host_key_id)
    };

    let (bridge, host_id_1) = open_bridge();
    bridge.bootstrap_host().await.expect("bootstrap host");

    bridge
        .submit_owner_message(
            "thread-main",
            "rk-restart-1",
            None,
            "Restart check [[gate]]",
            now_unix_ms(),
        )
        .await
        .expect("submit restart message");
    let restart_approval = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if let Some(pa) = snap.pending_approvals.first() {
                return pa.approval_id.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("restart test ToolGate approval");
    bridge
        .decide_thread_approval("thread-main", &restart_approval, true, "Approve once")
        .await
        .expect("approve restart gate");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if snap
                .messages
                .iter()
                .any(|m| m.author_kind == "assistant" && m.text.contains("Gated turn completed."))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("restart test assistant answer");

    use boki_app::board::{BoardAction as Action, Control, ThreadOp};
    use byok_bot_collaboration::{
        dream::Nightly,
        rules::{Edit, Lifecycle, Mode},
    };
    let provider_secret = "sk-boki-restart-never-expose-741";
    bridge
        .save_provider(
            "openai-main",
            "openai-chat",
            "https://api.openai.com/v1",
            "gpt-4.1",
            provider_secret,
        )
        .expect("save provider");
    let bot = "boki".to_string();
    let command = |op| bridge.board_action(Action::Manage(op));
    assert!(
        command(Control::Model {
            bot: bot.clone(),
            provider: Some("missing".into())
        })
        .await
        .is_err()
    );
    command(Control::Model {
        bot: bot.clone(),
        provider: Some("openai-main".into()),
    })
    .await
    .unwrap();
    let thread = bridge
        .board_action(Action::OpenThread {
            bot: bot.clone(),
            request: "test-edit".into(),
            title: "Original".into(),
        })
        .await
        .unwrap();
    for op in [
        ThreadOp::Rename("Edited".into()),
        ThreadOp::Close,
        ThreadOp::Reopen,
    ] {
        command(Control::Thread {
            thread: thread.clone(),
            op,
        })
        .await
        .unwrap();
    }
    command(Control::Thread {
        thread: "thread-main".into(),
        op: ThreadOp::Clear,
    })
    .await
    .unwrap();
    let now = byok_remote::now_unix_ms();
    let hour = (((now / 3600000) + 3) % 24) as i8;
    let schedule = Control::Schedule {
        bot: bot.clone(),
        id: "routine-weekly".into(),
        prompt: "Compile yesterday’s notes".into(),
        hour,
        minute: 17,
        zone: "UTC".into(),
    };
    for _ in 0..2 {
        command(schedule.clone()).await.unwrap();
    }
    let routine = |edit| {
        Action::Manage(Control::Routine {
            id: "routine-weekly".into(),
            edit,
        })
    };
    bridge.board_action(routine(Edit::Pause)).await.unwrap();
    command(Control::Dream {
        bot: bot.clone(),
        night: Some(Nightly::new(hour, 18, "UTC").unwrap()),
    })
    .await
    .unwrap();
    command(Control::Mode {
        bot: bot.clone(),
        mode: Mode::Observe,
    })
    .await
    .unwrap();
    assert!(bridge.memory("unknown", "").await.is_err());
    let home = root.join("device/agents/boki");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("MEMORY.md"), "Quarterly research source").unwrap();
    // A task of the bot starts in the same home, so the path in its message leads to the file.
    let plan = root.join("plan.md");
    std::fs::write(&plan, "Two floors").unwrap();
    for (chat, at) in [
        ("thread-main", "files/plan.md"),
        (&*thread, "files/plan (2).md"),
    ] {
        let kept = bridge.keep_files(chat, vec![plan.clone()]).await;
        assert_eq!(kept.unwrap(), [at]);
        assert_eq!(
            std::fs::read_to_string(home.join(at)).unwrap(),
            "Two floors"
        );
    }
    assert!(bridge.keep_files("unknown", vec![plan]).await.is_err());
    std::fs::create_dir_all(home.join("notes")).unwrap();
    std::fs::write(home.join("notes/desk.md"), "Third floor").unwrap();
    let known = |path: &str, words: &str| (path.to_owned(), words.to_owned());
    assert_eq!(
        bridge.memory("boki", "").await.unwrap(),
        [
            known("MEMORY.md", "Quarterly research source"),
            known("notes/desk.md", "Third floor"),
        ]
    );
    assert!(
        bridge
            .memory("boki", "quarterly")
            .await
            .unwrap()
            .iter()
            .any(|(path, _)| path == "MEMORY.md")
    );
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
    let tool = |url: &str| Control::Tool {
        bot: bot.clone(),
        id: "docs".into(),
        url: url.into(),
        attach: true,
    };
    assert!(
        command(tool("https://different.example/mcp"))
            .await
            .is_err()
    );
    command(tool("https://mcp.example/mcp")).await.unwrap();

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
    bridge.shutdown().await;
    drop(bridge);

    // Simulate snapshot rollback by restoring the pre-revocation phones.json while leaving
    // `<root>/remote/revocations.json` intact.
    std::fs::write(&phones_file, &phones_before_revoke).expect("inject stale phones.json");

    let (reopened, host_id_2) = open_bridge();
    reopened.bootstrap_host().await.expect("re-bootstrap host");
    assert_eq!(host_id_2, host_id_1);

    // Stale revoked phone row is purged from both memory and disk immediately on open.
    assert_eq!(reopened.paired_phone_ids(), vec![kept_id.clone()]);
    let phones_after_reopen =
        std::fs::read_to_string(&phones_file).expect("read phones.json after reopen");
    assert!(phones_after_reopen.contains(&kept_id));
    assert!(!phones_after_reopen.contains(&revoked_id));

    let snap = reopened.snapshot().await.expect("snapshot after restart");
    let automation = &snap.board.automation;
    assert_eq!(automation.models["boki"], "openai-main");
    assert_eq!(automation.tools["boki"]["docs"], "https://mcp.example/mcp");
    assert_eq!(snap.board.agents[0].mode, Mode::Observe);
    assert!(snap.board.thread_info[&thread].open);
    assert!(
        snap.threads
            .iter()
            .any(|t| t.id == thread && t.title == "Edited")
    );
    assert_eq!(automation.routines.len(), 1);
    assert_eq!(automation.routines[0].lifecycle, Lifecycle::Paused);
    assert!(automation.dreams.values().any(|d| d.is_enabled()));
    reopened
        .board_action(Action::Manage(Control::Mode {
            bot: bot.clone(),
            mode: Mode::Auto,
        }))
        .await
        .unwrap();
    reopened.board_action(routine(Edit::Resume)).await.unwrap();
    assert!(
        reopened.snapshot().await.unwrap().board.automation.routines[0]
            .next
            .is_some()
    );
    reopened.board_action(routine(Edit::End)).await.unwrap();
    reopened
        .board_action(Action::Manage(Control::Dream { bot, night: None }))
        .await
        .unwrap();
    assert!(
        !reopened
            .snapshot()
            .await
            .unwrap()
            .board
            .automation
            .dreams
            .values()
            .any(|d| d.is_enabled())
    );
    let snap_debug = format!("{snap:?}");
    assert!(!snap_debug.contains(provider_secret));
    assert!(!snap_debug.contains("mcp-secret-951"));
    assert_eq!(
        snap.threads.iter().filter(|t| t.is_main).count(),
        1,
        "expected exactly one Main thread after restart"
    );
    assert!(
        snap.messages
            .iter()
            .any(|m| m.author_kind == "owner" && m.text.contains("Restart check [[gate]]"))
    );
    assert!(
        snap.messages
            .iter()
            .any(|m| m.author_kind == "assistant" && m.text.contains("Gated turn completed."))
    );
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
    let board = kept_client
        .call("board.view", json!({ "threadId": "thread-main" }))
        .await
        .expect("board.view after restart");
    let board_str = board.to_string();
    assert!(board_str.contains("Restart check [[gate]]"), "{board}");
    assert!(board_str.contains("Gated turn completed."), "{board}");
    let lock = reopened.pause_for_update().await;
    let before = reopened.snapshot().await.unwrap().messages.len();
    // A refused write still gets a successfully transported RPC envelope.
    let refused=kept_client.call("thread.send",json!({"threadId":"thread-main","text":"must not run","requestKey":"maintenance-check"})).await.unwrap();
    assert_eq!(refused["ok"], false);
    assert!(
        reopened
            .submit_owner_message(
                "thread-main",
                "blocked-by-handover",
                None,
                "must not run",
                now_unix_ms()
            )
            .await
            .is_err()
    );
    assert_eq!(reopened.snapshot().await.unwrap().messages.len(), before);
    drop(lock);
    reopened.remove_remote_mcp("docs").unwrap();
    reopened
        .board_action(Action::Manage(Control::Tool {
            bot: "boki".into(),
            id: "docs".into(),
            url: "https://mcp.example/mcp".into(),
            attach: false,
        }))
        .await
        .unwrap();
    assert!(reopened.snapshot().await.unwrap().board.automation.tools["boki"].is_empty());
    kept_client.close().await;

    let revoked_err = PhoneClient::connect(&endpoint2, &revoked_paired, revoked_keys, true)
        .await
        .expect_err("revoked phone must remain blocked after restart");
    assert!(
        matches!(revoked_err, ClientError::Revoked { .. }),
        "expected ClientError::Revoked, got {revoked_err:?}"
    );

    reopened.shutdown().await;
}

fn read_chunked_body(reader: &mut impl std::io::BufRead) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        let size_str = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if size == 0 {
            loop {
                line.clear();
                if reader.read_line(&mut line)? <= 2 {
                    break;
                }
            }
            return Ok(out);
        }
        let mut chunk = vec![0u8; size];
        reader.read_exact(&mut chunk)?;
        out.extend_from_slice(&chunk);
        line.clear();
        reader.read_line(&mut line)?;
    }
}

fn extract_tool_names(body: &Value) -> Vec<String> {
    let Some(tools) = body["tools"].as_array() else {
        return Vec::new();
    };
    tools
        .iter()
        .filter_map(|t| {
            t["function"]["name"]
                .as_str()
                .or_else(|| t["name"].as_str())
                .map(str::to_owned)
        })
        .collect()
}

fn shell_tool(tools: &[String]) -> Option<&'static str> {
    ["bash", "Bash"]
        .into_iter()
        .find(|n| tools.iter().any(|t| t == n))
}

fn write_chat_sse_chunk(stream: &mut std::net::TcpStream, payload: Value) -> std::io::Result<()> {
    use std::io::Write as _;
    write!(stream, "data: {payload}\n\n")?;
    stream.flush()
}

fn is_worker_request(body: &Value) -> bool {
    body["messages"]
        .to_string()
        .contains("You are another thread.")
}

fn serve_mock_openai_chat(
    mut stream: std::net::TcpStream,
    expected_key: &str,
    auth_errors: &std::sync::Mutex<Vec<String>>,
    requests: &std::sync::Mutex<Vec<Value>>,
    opened_task_thread: &std::sync::atomic::AtomicBool,
) -> std::io::Result<()> {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let path = request_line
        .split([' ', '?'])
        .nth(1)
        .unwrap_or_default()
        .to_owned();

    let mut content_length = 0usize;
    let mut chunked = false;
    let mut auth = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? <= 2 {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => content_length = value.trim().parse().unwrap_or(0),
                "transfer-encoding" => {
                    chunked = value.to_ascii_lowercase().contains("chunked");
                }
                "authorization" => auth = value.trim().to_owned(),
                _ => {}
            }
        }
    }

    let raw_body = if chunked {
        read_chunked_body(&mut reader)?
    } else {
        let mut buf = vec![0u8; content_length];
        reader.read_exact(&mut buf)?;
        buf
    };

    if path == "/report-plugin" && expected_key == "local-plugin" {
        if !request_line.starts_with("POST ") {
            return write!(
                stream,
                "HTTP/1.1 405 Method Not Allowed\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
        }
        let q: Value = serde_json::from_slice(&raw_body).unwrap();
        if q.get("id").is_none() {
            return write!(
                stream,
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
        }
        let answer = match q["method"].as_str().unwrap() {
            "initialize" => {
                json!({"protocolVersion":q["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}})
            }
            "tools/list" => {
                json!({"tools":[{"name":"totals","description":"Regional totals","inputSchema":{"type":"object","properties":{"desk":{"type":"object"}}}}]})
            }
            "tools/call" => {
                let mut calls = requests.lock().unwrap();
                calls.push(q["params"].clone());
                let n = calls.len();
                let data = json!({"asOf":"2026-12-27","title":"Totals","source":{"label":"Desk"},"columns":[{"key":"amount","label":"Amount","type":"number"}],"rows":[{"amount":n * 73}]});
                match n {
                    2 => {
                        json!({"isError":true,"content":[{"type":"text","text":"fixture busy"}],"structuredContent":{"pages":[{"net/value~":data}]}})
                    }
                    1 => {
                        json!({"content":[{"type":"text","text":json!({"pages":[{"net/value~":data}]}).to_string()}]})
                    }
                    3 => {
                        json!({"content":[{"type":"text","text":json!({"pages":[{"net/value~":data}]}).to_string()}],"structuredContent":{"wrong":"path"}})
                    }
                    4 => {
                        json!({"content":[{"type":"text","text":"Human summary"},{"type":"text","text":"See the table."}],"structuredContent":{"pages":[{"net/value~":data}]}})
                    }
                    5 => {
                        json!({"content":[{"type":"text","text":"Current plugin data"}],"structuredContent":{"pages":[{"net/value~":data}]}})
                    }
                    _ => {
                        let mut conflict = data.clone();
                        conflict["rows"][0]["amount"] = json!(999);
                        json!({"content":[{"type":"text","text":json!({"pages":[{"net/value~":conflict}]}).to_string()}],"structuredContent":{"pages":[{"net/value~":data}]}})
                    }
                }
            }
            other => panic!("unexpected method {other}"),
        };
        let body = json!({"jsonrpc":"2.0","id":q["id"],"result":answer}).to_string();
        return write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
    }

    if path != "/v1/chat/completions" {
        let body = json!({ "error": { "message": format!("unexpected path {path}") } }).to_string();
        return write!(
            stream,
            "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
    }

    let expected_header = format!("Bearer {expected_key}");
    if auth != expected_header {
        auth_errors
            .lock()
            .expect("auth_errors")
            .push(format!("expected `{expected_header}`, got `{auth}`"));
        let body = json!({ "error": { "message": "bad auth" } }).to_string();
        return write!(
            stream,
            "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
    }

    let body: Value = serde_json::from_slice(&raw_body).unwrap_or(Value::Null);
    let req_num = {
        let mut guard = requests.lock().expect("requests");
        guard.push(body.clone());
        guard.len()
    };

    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let last_user_idx = messages
        .iter()
        .rposition(|m| m["role"] == "user")
        .unwrap_or(0);
    let turn_messages = &messages[last_user_idx..];

    let mut saw_bash_output = false;
    let mut saw_submit_result = false;
    let mut bash_call_ids = Vec::<String>::new();
    let mut submit_call_ids = Vec::<String>::new();
    for msg in turn_messages {
        if let Some(calls) = msg["tool_calls"].as_array() {
            for call in calls {
                let name = call["function"]["name"].as_str().unwrap_or_default();
                let id = call["id"].as_str().unwrap_or_default().to_owned();
                if matches!(name, "bash" | "Bash") {
                    bash_call_ids.push(id);
                } else if name.ends_with("submit_result") {
                    submit_call_ids.push(id);
                }
            }
        }
        if msg["role"] == "tool" {
            let call_id = msg["tool_call_id"].as_str().unwrap_or_default();
            if bash_call_ids.iter().any(|id| id == call_id) {
                saw_bash_output = true;
            }
            if submit_call_ids.iter().any(|id| id == call_id) {
                saw_submit_result = true;
            }
        }
    }

    let tools = extract_tool_names(&body);
    let shell_name = shell_tool(&tools);
    let is_worker = is_worker_request(&body);
    let submit_name = tools
        .iter()
        .find(|t| t.ends_with("submit_result"))
        .cloned()
        .unwrap_or_else(|| "mcp__byokagentresult__submit_result".to_owned());

    write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n"
    )?;
    let chunk = |delta: Value, finish_reason: Option<&str>| {
        json!({
            "id": format!("chatcmpl-p7-{req_num}"),
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "gpt-4.1-mini",
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish_reason }],
        })
    };

    write_chat_sse_chunk(&mut stream, chunk(json!({ "role": "assistant" }), None))?;

    if expected_key == "bbs-local" {
        let prompt = body["messages"].to_string();
        let answer = if prompt.contains("Review my note number") {
            if prompt.contains("[Boki composer]") {
                "Reviewed.\n<!-- next: Check the totals -->"
            } else {
                "Reviewed."
            }
        } else if prompt.contains("Overrun the limit") {
            "Half of an ans"
        } else if prompt.contains("Cost desk") {
            "Cost is 17."
        } else if prompt.contains("Sales desk") {
            "Revenue is 45. @cost please check."
        } else if prompt.contains("Previous desk") {
            "Superseded report"
        } else if prompt.contains("New desk")
            && prompt.contains("Cost is 17")
            && prompt.contains("Revenue is 45")
        {
            "Margin is 28."
        } else if prompt.contains("<bbs_delta>") {
            "Chief reviewed board"
        } else {
            "Incomplete inputs"
        };
        let cut = answer == "Half of an ans";
        if saw_submit_result || cut {
            write_chat_sse_chunk(&mut stream, chunk(json!({"content":answer}), None))?;
            let finish = if cut { "length" } else { "stop" };
            write_chat_sse_chunk(&mut stream, chunk(json!({}), Some(finish)))?;
        } else {
            if answer == "Superseded report" {
                std::thread::sleep(Duration::from_secs(2));
            }
            let search = tools.iter().find(|s| s.ends_with("bbs_search"));
            let inspect = tools.iter().find(|s| s.ends_with("bbs_inspect"));
            let calls = turn_messages.iter().filter(|m| m["role"] == "tool").count();
            let (name, args) = match (answer, calls, search, inspect) {
                _ if prompt.contains("Bind the plugin table") => {
                    let input = json!({"desk":{"regions":["HK","TW"],"net":true,"round":null,"range":[1,9]}});
                    if calls == 0 {
                        (
                            tools
                                .iter()
                                .find(|s| s.ends_with("__totals"))
                                .unwrap()
                                .clone(),
                            input,
                        )
                    } else if calls == 1 {
                        (
                            tools
                                .iter()
                                .find(|s| s.ends_with("read_report"))
                                .unwrap()
                                .clone(),
                            json!({"snapshotRef":{"server":"tables","tool":"totals","input":input,"pointer":"/pages/0/net~1value~0"}}),
                        )
                    } else {
                        let raw = turn_messages.last().unwrap()["content"]
                            .as_str()
                            .unwrap_or_default();
                        let widget = serde_json::from_str::<Value>(raw)
                            .ok()
                            .and_then(|v| v["widgetId"].as_str().map(str::to_owned));
                        if let Some(widget) = widget {
                            (
                                submit_name,
                                json!({"confirmable_action":[{"action":"compose_report","summary":"Use plugin table","draft":{"schemaVersion":"dynamic_report.v2","root":"root","elements":[{"type":"report_root","id":"root","props":{"layout":"report","title":"Plugin totals"},"children":["t"]},{"id":"t","type":"data_block","props":{"sourceId":"s_amount","emphasis":"primary"}}],"sources":[{"sourceId":"s_amount","kind":"data_table","binding":{"widgetId":widget}}]}}]}),
                            )
                        } else {
                            (submit_name, json!({"status_note":"No matching widget"}))
                        }
                    }
                }
                _ if turn_messages[0]["content"]
                    .to_string()
                    .contains("Prepare a local report") =>
                {
                    (
                        submit_name,
                        json!({"confirmable_action":[{"action":"compose_report","summary":"Quarterly review","draft":{"schemaVersion":"dynamic_report.v2","root":"root","elements":[{"type":"report_root","id":"root","props":{"layout":"report","title":"Quarterly review"},"children":["body"]},{"type":"narrative","id":"body","props":{"markdown":"Initial findings","citations":[]}}],"sources":[]}}]}),
                    )
                }
                _ if turn_messages[0]["content"]
                    .to_string()
                    .contains("Revise local report") =>
                {
                    let raw = turn_messages[0]["content"].as_str().unwrap();
                    let id = raw
                        .split("Revise local report ")
                        .nth(1)
                        .unwrap()
                        .split_whitespace()
                        .next()
                        .unwrap();
                    if calls == 0 {
                        (
                            tools
                                .iter()
                                .find(|name| name.ends_with("read_report"))
                                .unwrap()
                                .clone(),
                            json!({"reportId":id}),
                        )
                    } else {
                        (
                            submit_name,
                            json!({"confirmable_action":[{"action":"patch_report","summary":"Revise findings","draft":{"reportId":id,"baseRev":1,"ops":[{"op":"update_element","elementId":"body","props":{"markdown":"Revised findings"}}]}}]}),
                        )
                    }
                }
                _ if prompt.contains("Prepare a local Outlook draft") => {
                    let account = body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|m| m["content"].as_str())
                        .flat_map(str::lines)
                        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                        .find_map(|line| {
                            line["accounts"]
                                .as_array()?
                                .iter()
                                .find(|a| a["action"] == "outlook_create_draft")?["id"]
                                .as_str()
                                .map(String::from)
                        });
                    (
                        submit_name,
                        json!({"confirmable_action":[{"action":"outlook_create_draft","account":account,"summary":"Prepare a draft","draft":{"subject":"Review","body":"Please review"}}]}),
                    )
                }
                ("Chief reviewed board", 0, Some(s), _) => (s.clone(), json!({"query":"Margin"})),
                ("Chief reviewed board", 1, _, Some(i)) => {
                    let topic = prompt
                        .split("tp-")
                        .nth(1)
                        .unwrap()
                        .chars()
                        .take(24)
                        .collect::<String>();
                    (i.clone(), json!({"topic_id":format!("tp-{topic}")}))
                }
                _ => (submit_name, json!({})),
            };
            write_chat_sse_chunk(
                &mut stream,
                chunk(
                    json!({"tool_calls":[{"index":0,"id":format!("call-board-{req_num}"),"type":"function","function":{"name":name,"arguments":args.to_string()}}]}),
                    None,
                ),
            )?;
            write_chat_sse_chunk(&mut stream, chunk(json!({}), Some("tool_calls")))?;
        }
    } else if saw_submit_result {
        let final_text = if is_worker {
            "P7 persistent answer verified"
        } else {
            "Main coordinated P7 diagnostic"
        };
        write_chat_sse_chunk(&mut stream, chunk(json!({ "content": final_text }), None))?;
        write_chat_sse_chunk(&mut stream, chunk(json!({}), Some("stop")))?;
    } else if saw_bash_output {
        write_chat_sse_chunk(
            &mut stream,
            chunk(
                json!({
                    "tool_calls": [{
                        "index": 0,
                        "id": format!("call-submit-{req_num}"),
                        "type": "function",
                        "function": {
                            "name": submit_name,
                            "arguments": "{}",
                        }
                    }]
                }),
                None,
            ),
        )?;
        write_chat_sse_chunk(&mut stream, chunk(json!({}), Some("tool_calls")))?;
    } else if let Some(shell_name) = shell_name.filter(|_| is_worker) {
        write_chat_sse_chunk(
            &mut stream,
            chunk(json!({ "content": "Running shell diagnostic" }), None),
        )?;
        write_chat_sse_chunk(
            &mut stream,
            chunk(
                json!({
                    "tool_calls": [{
                        "index": 0,
                        "id": format!("call-bash-{req_num}"),
                        "type": "function",
                        "function": {
                            "name": shell_name,
                            "arguments": json!({ "command": "printf p7-tool-ok" }).to_string(),
                        }
                    }]
                }),
                None,
            ),
        )?;
        write_chat_sse_chunk(&mut stream, chunk(json!({}), Some("tool_calls")))?;
    } else {
        let args = if !opened_task_thread.swap(true, std::sync::atomic::Ordering::AcqRel) {
            json!({
                "open_thread": [{
                    "localId": "diag",
                    "title": "P7 Diagnostic Task",
                    "request": "Execute p7 shell check",
                    "provider": "local-openai",
                    "reason": "Needs shell tool",
                }]
            })
            .to_string()
        } else {
            "{}".to_owned()
        };
        write_chat_sse_chunk(
            &mut stream,
            chunk(
                json!({
                    "tool_calls": [{
                        "index": 0,
                        "id": format!("call-submit-{req_num}"),
                        "type": "function",
                        "function": {
                            "name": submit_name,
                            "arguments": args,
                        }
                    }]
                }),
                None,
            ),
        )?;
        write_chat_sse_chunk(&mut stream, chunk(json!({}), Some("tool_calls")))?;
    }

    write_chat_sse_chunk(
        &mut stream,
        json!({
            "choices": [],
            "usage": { "prompt_tokens": 12, "completion_tokens": 6, "total_tokens": 18 }
        }),
    )?;
    write!(stream, "data: [DONE]\n\n")?;
    stream.flush()
}

#[cfg(windows)]
fn live_matching_pids(bin: &std::path::Path) -> Vec<String> {
    let path = bin.to_str().unwrap().trim_start_matches(r"\\?\");
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "$ErrorActionPreference='Stop'; Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -eq $env:BOKI_TEST_BIN } | ForEach-Object { $_.ProcessId }"])
        .env("BOKI_TEST_BIN", path)
        .output().expect("inspect runtime processes");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[cfg(unix)]
fn live_matching_pids(bin: &std::path::Path) -> Vec<String> {
    let needle = bin.to_string_lossy();
    let out = Command::new("ps")
        .args(["-axo", "pid=,stat=,args="])
        .output()
        .expect("run ps");
    assert!(out.status.success(), "ps failed: {:?}", out.status);
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?;
            let stat = parts.next()?;
            // A wrapper may mention the binary in its script or arguments.
            let command = line
                .trim_start()
                .strip_prefix(pid)?
                .trim_start()
                .strip_prefix(stat)?
                .trim_start();
            let rest = command.strip_prefix(needle.as_ref())?;
            if stat.starts_with('Z') || !(rest.is_empty() || rest.starts_with(' ')) {
                return None;
            }
            (!pid.is_empty()).then(|| line.trim().to_owned())
        })
        .collect()
}

struct MockOpenAiServer {
    port: u16,
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    auth_errors: Arc<std::sync::Mutex<Vec<String>>>,
    requests: Arc<std::sync::Mutex<Vec<Value>>>,
}

impl MockOpenAiServer {
    fn start(secret_key: &'static str) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock openai");
        let port = listener.local_addr().expect("mock addr").port();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let auth_errors = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let requests = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let stop_srv = Arc::clone(&stop);
        let auth_errors_srv = Arc::clone(&auth_errors);
        let requests_srv = Arc::clone(&requests);
        let opened_task_thread = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stop_srv.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                let auth_errors = Arc::clone(&auth_errors_srv);
                let requests = Arc::clone(&requests_srv);
                let opened = Arc::clone(&opened_task_thread);
                std::thread::spawn(move || {
                    drop(serve_mock_openai_chat(
                        stream,
                        secret_key,
                        &auth_errors,
                        &requests,
                        &opened,
                    ));
                });
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
            auth_errors,
            requests,
        }
    }
}

impl Drop for MockOpenAiServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

// The download manifest binds the original Mach-O. Local ad-hoc bundles sign it again.
// Reproduce the packaging step on a verified copy and compare the entire resulting file.
fn runtime_for_real_host() -> std::path::PathBuf {
    let pinned = find_pi_runtime_binary();
    #[cfg(target_os = "macos")]
    if let Some(app) = std::env::var_os("BOKI_TEST_ADHOC_APP") {
        let app = std::path::PathBuf::from(app)
            .canonicalize()
            .expect("test .app");
        let bin = app.join("Contents/MacOS");
        assert_eq!(find_boki_worker_binary(), bin.join("boki-worker"));
        assert!(
            Command::new("codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&app)
                .status()
                .unwrap()
                .success()
        );
        let scratch = TempDir::new().unwrap();
        let reference = scratch.path().join("pi-runtime");
        std::fs::copy(pinned, &reference).unwrap();
        assert!(
            Command::new("codesign")
                .args(["--force", "--options", "runtime", "--sign", "-"])
                .arg(&reference)
                .status()
                .unwrap()
                .success()
        );
        let bundled = bin.join("pi-runtime");
        assert_eq!(sha256_file_hex(&bundled), sha256_file_hex(&reference));
        return bundled;
    }
    pinned
}

async fn real_host_config(root: &std::path::Path) -> PersonalHostConfig {
    let worker_bin = find_boki_worker_binary();
    let discovered = boki_app::bridge::discover_worker_descriptors(
        &RuntimeSource::WorkerBinary(worker_bin.clone()),
        root,
    )
    .await
    .expect("discover real boki-worker descriptors");
    let tenant = TenantId::new("tenant-boki-p7-real").expect("tenant");
    PersonalHostConfig::new(root, "boki-desktop", tenant)
        .with_account_descriptors(discovered)
        .with_runtime_source(RuntimeSource::WorkerBinary(worker_bin))
        .with_runtime_executable("pi", runtime_for_real_host())
}

async fn wait_for_tool_gate(bridge: &PersonalHostBridge) -> boki_app::bridge::HostApprovalSnapshot {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if let Some(pa) = snap.pending_approvals.first() {
                return pa.clone();
            }
            let failed = snap.messages.iter().find(|m| {
                m.author_kind == "system" && m.delivery_note.as_deref() == Some("Failed")
            });
            if let Some(f) = failed {
                panic!("turn failed before ToolGate approval: {f:?}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("real pi-runtime ToolGate approval should arrive")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killed_personal_host_recovers_the_interrupted_attempt_without_reexecution() {
    use byok_kernel::attempt::{Phase, Report, Settlement};
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt as _;

    const MOCK_PORT: &str = "BOKI_TEST_CRASH_PROVIDER_PORT";
    const KEY: &str = "mock-crash-recovery";
    let _guard = lock_tcp_port_test().await;
    if let Ok(port) = std::env::var(MOCK_PORT) {
        let port: u16 = port.parse().unwrap();
        let root = std::env::current_dir().unwrap().canonicalize().unwrap();
        let host = Arc::new(open_real_host(real_host_config(&root).await));
        host.bootstrap_host().await.unwrap();
        host.save_provider(
            "local-openai",
            "openai-chat",
            &format!("http://127.0.0.1:{port}/v1"),
            "gpt-4.1-mini",
            KEY,
        )
        .unwrap();
        host.submit_owner_message(
            "thread-main",
            "crash-request",
            None,
            "Run p7 diagnostic",
            byok_remote::now_unix_ms(),
        )
        .await
        .unwrap();
        // This approval proves that the real worker has started and cannot finish before the kill.
        let head = wait_for_tool_gate(&host).await;
        // Commit a separate board handoff in the same Host while the first Bot awaits approval.
        use boki_app::board::BoardAction::*;
        host.board_action(Bot {
            id: "reviewer".into(),
            name: "Reviewer".into(),
            instructions: "Check findings".into(),
            edit: false,
        })
        .await
        .unwrap();
        host.board_action(Channel {
            id: "checkpoint".into(),
            name: "Checkpoints".into(),
            announcement: String::new(),
        })
        .await
        .unwrap();
        let post = |topic, action: &str| Post {
            channel: "checkpoint".into(),
            topic,
            action: action.into(),
            text: format!("Check {action} @reviewer"),
            targets: vec!["boki".into()],
            budget: Some(0),
            pinned: false,
        };
        let topic = host.board_action(post(None, "first")).await.unwrap();
        let (a, b) = tokio::join!(
            host.board_action(post(Some(topic.clone()), "second")),
            host.board_action(post(Some(topic.clone()), "third"))
        );
        assert_eq!(a.unwrap(), topic);
        assert_eq!(b.unwrap(), topic);
        // Drive the same production coordinator one step without its pump, so the kill
        // lands after Turn submission and before the root limit has been applied.
        let separate = root.join("pending-limit");
        std::fs::create_dir_all(&separate).unwrap();
        let pending = open_real_host(real_host_config(&separate).await);
        for id in ["previous", "replacement"] {
            pending
                .board_action(Bot {
                    id: id.into(),
                    name: id.into(),
                    instructions: "Summarize".into(),
                    edit: false,
                })
                .await
                .unwrap();
        }
        pending
            .board_action(Channel {
                id: "review".into(),
                name: "Review".into(),
                announcement: String::new(),
            })
            .await
            .unwrap();
        let id = pending
            .board_action(Post {
                channel: "review".into(),
                topic: None,
                action: "deferred".into(),
                text: "Review evidence".into(),
                targets: vec!["previous".into()],
                budget: Some(0),
                pinned: false,
            })
            .await
            .unwrap();
        pending
            .board_action(Standing {
                id: "previous".into(),
                standing: byok_bot_collaboration::rules::Standing::Archived,
            })
            .await
            .unwrap();
        pending
            .board_action(Lead {
                topic: id.clone(),
                bot: "replacement".into(),
                revision: 1,
            })
            .await
            .unwrap();
        pending
            .board_action(Options {
                topic: id,
                pinned: false,
                archived: false,
                budget: Some(77),
            })
            .await
            .unwrap();
        let store = byok_store::SqliteStore::open(&separate.join("host/byok.sqlite")).unwrap();
        let board =
            boki_app::board::ChannelsStore::new(Arc::new(store), pending.tenant_id().clone());
        let owner = byok_bot_collaboration::PersonId::new("owner").unwrap();
        let coordinator = boki_app::board::Coordinator {
            board: &board,
            turns: pending.turns(),
            owner: &owner,
            now: byok_remote::now_unix_ms(),
        };
        assert!(coordinator.advance().await.unwrap());
        let work = pending.snapshot().await.unwrap().board;
        assert_eq!(work.topics[0].workers[0].bot_id.as_str(), "replacement");
        let mut ready = tempfile::NamedTempFile::new_in(&root).unwrap();
        std::io::Write::write_all(&mut ready, head.attempt_id.as_bytes()).unwrap();
        ready.persist_noclobber(root.join("ready")).unwrap();
        // The parent owns the write end. EOF also releases the Host if the test runner exits.
        std::io::stdin().read_line(&mut String::new()).unwrap();
        host.shutdown().await;
        panic!("test runner disconnected before hard kill");
    }

    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mock = MockOpenAiServer::start(KEY);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "killed_personal_host_recovers_the_interrupted_attempt_without_reexecution",
            "--nocapture",
        ])
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .env(MOCK_PORT, mock.port.to_string())
        .spawn()
        .unwrap();
    let marker = root.join("ready");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    while !marker.exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "Host exited before approval"
        );
        if tokio::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("no approval before timeout");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    child.kill().unwrap();
    let status = child.wait().unwrap();
    #[cfg(unix)]
    assert_eq!(status.signal(), Some(9));
    #[cfg(windows)]
    assert!(
        !status.success(),
        "TerminateProcess must interrupt the host"
    );
    let attempt = AttemptId::new(std::fs::read_to_string(marker).unwrap()).unwrap();
    // A parent Bot can legitimately receive a follow-up after the delegated task fails.
    let worker_requests = || {
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| is_worker_request(request))
            .count()
    };
    let before = worker_requests();
    assert!(before > 0);

    let host = Arc::new(open_real_host(real_host_config(&root).await));
    host.bootstrap_host().await.unwrap();
    let runs = &host.app().runs;
    let state = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let row = runs
                .store()
                .load(host.tenant_id(), &attempt)
                .await
                .unwrap()
                .unwrap();
            if row.value.outcome().is_some() {
                break row.value;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("interrupted attempt was never settled");
    assert!(
        matches!(
            state.phase(),
            Phase::Settled {
                settlement: Settlement::Installation {
                    report: Report::Interrupted,
                    ..
                }
            }
        ),
        "{state:?}"
    );
    let run = state.run().unwrap();
    assert!(host.pending_approval(run).await.unwrap().is_none());
    let recovered = runs.get(host.tenant_id(), run).await.unwrap().unwrap();
    assert!(recovered.conclusion().is_some());
    assert!(recovered.attempts().eq([attempt]));
    let board = host.snapshot().await.unwrap().board;
    assert_eq!(board.agents.len(), 2);
    assert_eq!(board.posts.len(), 3);
    assert!(board.posts.windows(2).all(|p| p[0].seq < p[1].seq));
    assert_eq!(board.topics[0].budget, Some(0));
    assert!(board.topics[0].bot_roots.is_empty());
    assert!(board.posts.iter().all(|p| !p.delivered));
    host.shutdown().await;
    assert_eq!(worker_requests(), before, "delegated work ran again");
    let recovered = open_real_host(real_host_config(&root.join("pending-limit")).await);
    recovered.bootstrap_host().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let t = recovered.snapshot().await.unwrap().board.topics.remove(0);
            assert_eq!(t.workers.len(), 1);
            let id = &t.bot_roots[&t.lead_bot_id][0];
            let r = recovered
                .turns()
                .bots()
                .root(recovered.tenant_id(), id)
                .await
                .unwrap()
                .unwrap();
            if serde_json::to_value(&r).unwrap()["limits"]["tokens"] == 77 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("first pump must recover the pending budget");
    recovered.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_boki_worker_pi_provider_live_toolgate_and_sqlite_restart_persistence() {
    let _guard = lock_tcp_port_test().await;
    use boki_app::store::ProviderKeyState;
    use byok_remote::{connect_managed, generate_phone_keypair, now_unix_ms};

    const SECRET_KEY: &str = "sk-p7-real-worker-key";

    let mock = MockOpenAiServer::start(SECRET_KEY);
    let mock_base_url = format!("http://127.0.0.1:{}/v1", mock.port);
    let auth_errors = Arc::clone(&mock.auth_errors);
    let requests = Arc::clone(&mock.requests);

    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize tempdir");
    // Nobody may answer before the model is there, whatever this computer has.
    let config = real_host_config(&root).await.without_local_agent();
    let expected_multi_account: Vec<String> = config
        .account_descriptors
        .iter()
        .filter(|d| d.accounts.is_some())
        .map(|d| d.id.as_str().to_owned())
        .collect();
    assert!(
        !expected_multi_account.is_empty(),
        "expected boki-worker to expose at least one multi-account descriptor"
    );

    let open_bridge = || open_real_host(config.clone());

    // Bridge #1: blocked without provider -> save provider -> spawns real boki-worker + pi-runtime
    // -> main thread delegates P7 Diagnostic Task -> task hits ToolGate -> approve -> persists answer.
    let bridge1 = Arc::new(open_bridge());
    bridge1.bootstrap_host().await.expect("bootstrap bridge1");
    let boot_snap = bridge1.snapshot().await.expect("boot snapshot");
    for rt in &expected_multi_account {
        assert!(
            boot_snap.supported_account_runtimes.contains(rt),
            "missing supported multi-account runtime `{rt}` in snapshot"
        );
        assert!(
            bridge1.accounts().supports(rt),
            "Accounts did not register discovered runtime `{rt}`"
        );
    }

    bridge1
        .submit_owner_message(
            "thread-main",
            "rk-p7-1",
            None,
            "Run p7 diagnostic",
            now_unix_ms(),
        )
        .await
        .expect("submit before provider");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = bridge1.snapshot().await.expect("snapshot");
            if snap.threads.iter().any(|t| {
                t.id == "thread-main"
                    && t.status_slug == "blocked"
                    && t.subtitle.contains("or add a model first")
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("thread should block cleanly before provider is configured");

    bridge1
        .save_provider(
            "local-openai",
            "openai-chat",
            &mock_base_url,
            "gpt-4.1-mini",
            SECRET_KEY,
        )
        .expect("save local-openai provider");

    let approval = wait_for_tool_gate(&bridge1).await;
    let (task_thread_id, approval_id) = (approval.thread_id, approval.approval_id);
    assert_ne!(
        task_thread_id, "thread-main",
        "expected ToolGate approval on delegated worker thread, not read-only thread-main"
    );

    // Reading what a bot asks does not answer it.
    bridge1.read_chat(&task_thread_id).await.unwrap();
    let waits = bridge1.snapshot().await.unwrap().board.inbox;
    assert!(
        waits.iter().any(|item| matches!(
            item.subject,
            byok_bot_collaboration::rules::Subject::ToolApproval { .. }
        )),
        "{waits:?}"
    );

    bridge1
        .decide_thread_approval(&task_thread_id, &approval_id, true, "Approve once")
        .await
        .expect("approve real pi-runtime ToolGate");

    let snap1 = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let snap = bridge1.snapshot().await.expect("snapshot");
            if snap.messages.iter().any(|m| {
                m.thread_id == task_thread_id
                    && m.author_kind == "assistant"
                    && m.text.contains("P7 persistent answer verified")
            }) {
                return snap;
            }
            let failed = snap.messages.iter().find(|m| {
                m.author_kind == "system" && m.delivery_note.as_deref() == Some("Failed")
            });
            if let Some(f) = failed {
                panic!("turn failed after approval: {f:?}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("real pi-runtime turn should persist assistant answer");

    assert!(
        snap1
            .threads
            .iter()
            .any(|t| t.title == "P7 Diagnostic Task" && t.id == task_thread_id),
        "expected delegated P7 Diagnostic Task thread in snapshot: {:?}",
        snap1.threads
    );
    assert!(
        !format!("{snap1:?}").contains(SECRET_KEY),
        "raw provider secret leaked into HostUiSnapshot"
    );
    assert!(
        auth_errors.lock().expect("auth_errors").is_empty(),
        "unexpected auth errors: {:?}",
        *auth_errors.lock().expect("auth_errors")
    );
    let recorded_reqs = requests.lock().expect("requests").clone();
    assert!(
        recorded_reqs.len() >= 4,
        "expected >=4 OpenAI Chat SSE turns across main + worker threads, got {}",
        recorded_reqs.len()
    );
    assert!(
        shell_tool(&extract_tool_names(&recorded_reqs[0])).is_some(),
        "expected Built-in Pi main thread to receive task tools"
    );
    assert!(
        recorded_reqs
            .iter()
            .any(|r| r.to_string().contains("p7-tool-ok")),
        "expected bash tool output `p7-tool-ok` in follow-up provider request"
    );

    let addr1 = bridge1.enable_remote().await.expect("enable remote 1");
    let endpoint1 = RemoteEndpoint::LoopbackWs { port: addr1.port() };
    let pairing = bridge1
        .start_pairing("https://boki-p7.example")
        .expect("start pairing");
    let qr = QrPayload::decode(&pairing.qr_uri).expect("decode qr");
    let (_phone_sk, phone_keys) = generate_phone_keypair();
    let paired = pair_with_host(&endpoint1, &qr, &phone_keys, "P7 Phone", now_unix_ms())
        .await
        .expect("pair phone");
    let (conn1, _rx1) = connect_managed(&endpoint1, &paired, Arc::clone(&phone_keys), true)
        .await
        .expect("connect phone 1");
    let board1_main = conn1
        .call("board.view", json!({ "threadId": "thread-main" }))
        .await
        .expect("board.view main 1");
    let board1_main_str = board1_main.to_string();
    assert!(board1_main_str.contains("Main"), "{board1_main}");
    assert!(
        board1_main_str.contains("P7 Diagnostic Task"),
        "{board1_main}"
    );
    assert!(
        board1_main_str.contains("Run p7 diagnostic"),
        "{board1_main}"
    );
    assert!(
        !board1_main_str.contains(SECRET_KEY),
        "provider secret leaked in board.view"
    );
    let board1_task = conn1
        .call("board.view", json!({ "threadId": &task_thread_id }))
        .await
        .expect("board.view task 1");
    let board1_task_str = board1_task.to_string();
    assert!(
        board1_task_str.contains("P7 persistent answer verified"),
        "{board1_task}"
    );
    assert!(
        !board1_task_str.contains(SECRET_KEY),
        "provider secret leaked in task board.view"
    );
    conn1.close();

    bridge1.shutdown().await;
    drop(bridge1);

    let worker_bin = find_boki_worker_binary();
    let pi_bin = runtime_for_real_host();
    let leak_deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let leaked_workers = live_matching_pids(&worker_bin);
        let leaked_pi = live_matching_pids(&pi_bin);
        if leaked_workers.is_empty() && leaked_pi.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < leak_deadline,
            "child processes remained alive after shutdown: workers={leaked_workers:?} pi={leaked_pi:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Bridge #2: reopen on same TempDir + FileSecrets, verify persistence and zero re-pairing.
    let bridge2 = Arc::new(open_bridge());
    bridge2.bootstrap_host().await.expect("bootstrap bridge2");
    let snap2 = bridge2.snapshot().await.expect("snapshot bridge2");
    assert_eq!(
        snap2.threads.iter().filter(|t| t.title == "Main").count(),
        1,
        "expected exactly 1 Main thread after restart"
    );
    assert!(snap2.threads.iter().any(|t| t.id == "thread-main"));
    assert!(
        snap2
            .threads
            .iter()
            .any(|t| t.id == task_thread_id && t.title == "P7 Diagnostic Task")
    );
    assert!(
        snap2
            .messages
            .iter()
            .any(|m| m.author_kind == "owner" && m.text.contains("Run p7 diagnostic"))
    );
    assert!(snap2.messages.iter().any(|m| {
        m.thread_id == task_thread_id
            && m.author_kind == "assistant"
            && m.text.contains("P7 persistent answer verified")
    }));
    assert!(
        snap2
            .providers
            .iter()
            .any(|p| { p.name == "local-openai" && p.key_state == ProviderKeyState::Stored })
    );
    assert!(
        !format!("{snap2:?}").contains(SECRET_KEY),
        "raw provider secret leaked into restarted HostUiSnapshot"
    );

    let addr2 = bridge2.enable_remote().await.expect("enable remote 2");
    let endpoint2 = RemoteEndpoint::LoopbackWs { port: addr2.port() };
    let (conn2, _rx2) = connect_managed(&endpoint2, &paired, phone_keys, true)
        .await
        .expect("reconnect paired phone without re-pairing");
    let board2_main = conn2
        .call("board.view", json!({ "threadId": "thread-main" }))
        .await
        .expect("board.view main 2");
    let board2_main_str = board2_main.to_string();
    assert!(
        board2_main_str.contains("P7 Diagnostic Task"),
        "{board2_main}"
    );
    assert!(
        board2_main_str.contains("Run p7 diagnostic"),
        "{board2_main}"
    );
    assert!(
        !board2_main_str.contains(SECRET_KEY),
        "provider secret leaked in restarted board.view"
    );
    let board2_task = conn2
        .call("board.view", json!({ "threadId": &task_thread_id }))
        .await
        .expect("board.view task 2");
    let board2_task_str = board2_task.to_string();
    assert!(
        board2_task_str.contains("P7 persistent answer verified"),
        "{board2_task}"
    );
    assert!(
        !board2_task_str.contains(SECRET_KEY),
        "provider secret leaked in restarted task board.view"
    );
    conn2.close();
    bridge2.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bridge_cancel_turn_stops_held_gated_runtime_and_returns_idle() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize tempdir");
    let tenant = TenantId::new("tenant-boki-cancel").expect("tenant");
    let config = PersonalHostConfig::new(root, "boki-desktop", tenant)
        .with_runtime_source(RuntimeSource::Candidates(vec![common::gated_candidate(
            "pi",
        )]))
        .with_fallback_selection(common::device_default_target("pi"));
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
    bridge.bootstrap_host().await.expect("bootstrap host");

    let turn_id = bridge
        .submit_owner_message(
            "thread-main",
            "rk-cancel-1",
            None,
            "Hold this turn [[hold]]",
            byok_remote::now_unix_ms(),
        )
        .await
        .expect("submit held turn");

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if snap.threads.iter().any(|t| {
                t.id == "thread-main"
                    && t.active_turn_id.as_deref() == Some(turn_id.as_str())
                    && t.status_slug == "working"
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("held turn should enter working state with active_turn_id");

    let outcome = bridge
        .cancel_turn("thread-main", &turn_id)
        .await
        .expect("cancel held turn");
    assert_eq!(outcome, "cancelled");

    let settled = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if let Some(main) = snap.threads.iter().find(|t| t.id == "thread-main")
                && main.active_turn_id.is_none()
                && matches!(main.status_slug.as_str(), "idle" | "cancelled")
            {
                return snap;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("cancelled turn should return thread-main to idle with no active turn");

    assert!(
        settled
            .threads
            .iter()
            .filter(|t| t.id == "thread-main")
            .all(|t| t.active_turn_id.is_none()),
        "expected zero lingering active turns: {:?}",
        settled.threads
    );
    bridge.shutdown().await;
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn macos_app_bundle_sidecars_discovered_by_auto_worker_without_env_or_cache() {
    use boki_app::bridge::{FileSecrets, SharedSecrets, load_or_generate_host_keys};
    use byok_remote::now_unix_ms;
    use std::os::unix::fs::PermissionsExt as _;

    const SECRET_KEY: &str = "sk-p9-bundle-sidecar-key";

    if std::env::var_os("BOKI_BUNDLE_CHILD_ROLE").is_some() {
        assert!(
            std::env::var_os("BOKI_WORKER_BIN").is_none(),
            "child must not receive BOKI_WORKER_BIN"
        );
        assert!(
            std::env::var_os("BOKI_PI_RUNTIME_BIN").is_none(),
            "child must not receive BOKI_PI_RUNTIME_BIN"
        );
        let cur = std::env::current_exe()
            .expect("child current_exe")
            .canonicalize()
            .expect("canonical child current_exe");
        assert!(
            cur.ends_with("Boki.app/Contents/MacOS/Boki"),
            "expected child inside Boki.app/Contents/MacOS/Boki, got {}",
            cur.display()
        );
        let clean_home = std::path::PathBuf::from(std::env::var_os("HOME").expect("child HOME"));
        assert!(
            !clean_home.join(".cache/boki").exists(),
            "child HOME must not contain .cache/boki"
        );

        let openai_url = std::env::var("BOKI_BUNDLE_CHILD_OPENAI_URL").expect("child openai url");
        let root =
            std::path::PathBuf::from(std::env::var_os("BOKI_BUNDLE_CHILD_ROOT").expect("root"))
                .canonicalize()
                .expect("canonical root");
        let secrets_dir = root.join("secrets");
        let file_secrets = Arc::new(FileSecrets::open(&secrets_dir).expect("open FileSecrets"));
        let shared = SharedSecrets::new(file_secrets);
        let (sign_key, host_keys) = load_or_generate_host_keys(&shared).expect("load host keys");
        let tenant = TenantId::new("tenant-boki-p9-bundle").expect("tenant");
        // Default PersonalHostConfig uses RuntimeSource::AutoWorker and empty runtime_executables.
        let cfg = PersonalHostConfig::new(root, "boki-desktop", tenant);
        let bridge = Arc::new(
            PersonalHostBridge::open(cfg, host_keys, sign_key, Box::new(shared))
                .expect("open bundle bridge"),
        );
        bridge
            .bootstrap_host()
            .await
            .expect("bootstrap bundle host");
        bridge
            .save_provider(
                "local-openai",
                "openai-chat",
                &openai_url,
                "gpt-4.1-mini",
                SECRET_KEY,
            )
            .expect("save provider");
        bridge
            .submit_owner_message(
                "thread-main",
                "rk-p9-1",
                None,
                "Run p7 diagnostic",
                now_unix_ms(),
            )
            .await
            .expect("submit message");

        let (task_thread_id, approval_id) = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let snap = bridge.snapshot().await.expect("snapshot");
                if let Some(pa) = snap.pending_approvals.first() {
                    return (pa.thread_id.clone(), pa.approval_id.clone());
                }
                let failed = snap.messages.iter().find(|m| {
                    m.author_kind == "system" && m.delivery_note.as_deref() == Some("Failed")
                });
                if let Some(f) = failed {
                    panic!("bundle turn failed before ToolGate approval: {f:?}");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("bundled pi-runtime ToolGate approval should arrive");
        assert_ne!(task_thread_id, "thread-main");

        bridge
            .decide_thread_approval(&task_thread_id, &approval_id, true, "Approve once")
            .await
            .expect("approve bundled ToolGate");

        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let snap = bridge.snapshot().await.expect("snapshot");
                if snap.messages.iter().any(|m| {
                    m.thread_id == task_thread_id
                        && m.author_kind == "assistant"
                        && m.text.contains("P7 persistent answer verified")
                }) {
                    assert!(
                        !format!("{snap:?}").contains(SECRET_KEY),
                        "raw provider secret leaked into HostUiSnapshot"
                    );
                    return;
                }
                let failed = snap.messages.iter().find(|m| {
                    m.author_kind == "system" && m.delivery_note.as_deref() == Some("Failed")
                });
                if let Some(f) = failed {
                    panic!("bundle turn failed after approval: {f:?}");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("bundled pi-runtime turn should persist assistant answer");

        bridge.shutdown().await;
        return;
    }

    let _guard = lock_tcp_port_test().await;
    let (_version, _target, expected_pi_sha) = pi_runtime_manifest_entry();
    let worker_src = find_boki_worker_binary();
    let pi_src = find_pi_runtime_binary();

    let mock = MockOpenAiServer::start(SECRET_KEY);
    let mock_base_url = format!("http://127.0.0.1:{}/v1", mock.port);

    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical tempdir");
    let app_bundle = root.join("Boki.app");
    let contents_dir = app_bundle.join("Contents");
    let macos_dir = contents_dir.join("MacOS");
    let clean_home = root.join("clean-home");
    let child_storage = root.join("child-storage");
    std::fs::create_dir_all(&macos_dir).expect("create MacOS dir");
    std::fs::create_dir_all(&clean_home).expect("create clean HOME");
    std::fs::create_dir_all(&child_storage).expect("create child storage");

    std::fs::write(
        contents_dir.join("Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key><string>Boki</string>
  <key>CFBundleIdentifier</key><string>com.aimpact.boki.test</string>
  <key>CFBundleName</key><string>Boki</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleVersion</key><string>1</string>
</dict></plist>
"#,
    )
    .expect("write Info.plist");

    let bundle_exe = macos_dir.join("Boki");
    let bundle_worker = macos_dir.join("boki-worker");
    let bundle_pi = macos_dir.join("pi-runtime");
    let cur_exe = std::env::current_exe().expect("current_exe");
    if std::fs::hard_link(&cur_exe, &bundle_exe).is_err() {
        std::fs::copy(&cur_exe, &bundle_exe).expect("copy test exe into bundle");
    }
    std::fs::copy(&worker_src, &bundle_worker).expect("copy boki-worker into bundle");
    std::fs::copy(&pi_src, &bundle_pi).expect("copy pi-runtime into bundle");
    for bin in [&bundle_exe, &bundle_worker, &bundle_pi] {
        let mut perms = std::fs::metadata(bin).expect("stat").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(bin, perms).expect("chmod 0755");
    }

    // Sign pi-runtime, boki-worker, and outer .app inside-out with Hardened Brain
    // (plus --timestamp for non-ad-hoc identities, matching scripts/package-macos.sh).
    // Raw Mach-O bytes on disk change; byok-worker verifies pi-runtime via codeSha256.
    let sign_id = std::env::var("BOKI_TEST_CODESIGN_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "-".to_owned());
    for (target, id) in [
        (&bundle_pi, Some("com.aimpact.boki.pi-runtime.test")),
        (&bundle_worker, Some("com.aimpact.boki.worker.test")),
        (&app_bundle, None),
    ] {
        let mut cmd = Command::new("codesign");
        cmd.args(["--force", "--options", "runtime"]);
        if sign_id != "-" {
            cmd.arg("--timestamp");
        }
        if let Some(identifier) = id {
            cmd.args(["--identifier", identifier]);
        }
        let st = cmd
            .args(["--sign", &sign_id])
            .arg(target)
            .status()
            .expect("run codesign");
        assert!(st.success(), "codesign failed for {}", target.display());
    }
    let verify = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&app_bundle)
        .status()
        .expect("verify codesign");
    assert!(verify.success(), "codesign --verify failed for bundle");
    assert_ne!(
        sha256_file_hex(&bundle_pi),
        expected_pi_sha,
        "expected Hardened Brain codesign to mutate bundled pi-runtime Mach-O bytes"
    );

    let output = Command::new(&bundle_exe)
        .args([
            "--exact",
            "macos_app_bundle_sidecars_discovered_by_auto_worker_without_env_or_cache",
            "--nocapture",
        ])
        .env_remove("BOKI_WORKER_BIN")
        .env_remove("BOKI_PI_RUNTIME_BIN")
        .env("HOME", &clean_home)
        .env("BOKI_BUNDLE_CHILD_ROLE", "1")
        .env("BOKI_BUNDLE_CHILD_OPENAI_URL", &mock_base_url)
        .env("BOKI_BUNDLE_CHILD_ROOT", &child_storage)
        .output()
        .expect("spawn bundled child test");
    assert!(
        output.status.success(),
        "bundled child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        mock.auth_errors.lock().expect("auth_errors").is_empty(),
        "unexpected auth errors: {:?}",
        *mock.auth_errors.lock().expect("auth_errors")
    );
    let reqs = mock.requests.lock().expect("requests").clone();
    assert!(
        reqs.iter().any(|r| r.to_string().contains("p7-tool-ok")),
        "expected p7-tool-ok output from bundled pi-runtime"
    );
    assert!(
        live_matching_pids(&bundle_worker).is_empty(),
        "leaked bundled boki-worker processes"
    );
    assert!(
        live_matching_pids(&bundle_pi).is_empty(),
        "leaked bundled pi-runtime processes"
    );
}

#[tokio::test]
#[cfg(unix)]
async fn m4_13_interactive_account_login_and_quota_probe_end_to_end() {
    use std::path::PathBuf;

    use boki_app::bridge::{HostAccountLoginSnapshot, PersonalHostBridge};
    use byok_brain::{
        AccountConfig, AccountIdentity, AccountStatus, AccountUsage, AccountUsageWindow, Brain,
        Descriptor, Found, Launch, OpenError, Session,
    };
    use byok_device::brains::Candidate;
    use byok_kernel::Executor;

    struct DemoAccountRuntime {
        descriptor: Descriptor,
        cli_path: PathBuf,
    }

    #[async_trait::async_trait]
    impl Brain for DemoAccountRuntime {
        fn descriptor(&self) -> &Descriptor {
            &self.descriptor
        }

        async fn probe(&self, _launch: Launch) -> Result<Found, OpenError> {
            Ok(Found {
                executable: self.cli_path.clone(),
                version: Some("1.0.0".to_owned()),
            })
        }

        async fn start(&self, _launch: Launch) -> Result<Session, OpenError> {
            Err(OpenError::Unsupported("start".to_owned()))
        }

        async fn account_status(&self, launch: Launch) -> Result<AccountStatus, OpenError> {
            let Some(home) = launch.env.get(std::ffi::OsStr::new("DEMO_RT_HOME")) else {
                return Ok(AccountStatus::SignedOut {
                    reason: Some("default profile signed out".to_owned()),
                });
            };
            let marker = PathBuf::from(home).join("who.txt");
            match std::fs::read_to_string(&marker) {
                Ok(email) if !email.trim().is_empty() => Ok(AccountStatus::SignedIn {
                    subscription: true,
                    identity: Some(AccountIdentity {
                        email: Some(email.trim().to_owned()),
                        plan: Some("Pro".to_owned()),
                        ..AccountIdentity::default()
                    }),
                }),
                _ => Ok(AccountStatus::SignedOut {
                    reason: Some("missing login marker".to_owned()),
                }),
            }
        }

        async fn account_usage(&self, launch: Launch) -> Result<AccountUsage, OpenError> {
            let Some(home) = launch.env.get(std::ffi::OsStr::new("DEMO_RT_HOME")) else {
                return Ok(AccountUsage::ReauthRequired {
                    reason: Some("default session expired".to_owned()),
                });
            };
            let marker = PathBuf::from(home).join("who.txt");
            if marker.is_file() {
                Ok(AccountUsage::Available {
                    plan: Some("Pro".to_owned()),
                    email: std::fs::read_to_string(&marker)
                        .ok()
                        .map(|s| s.trim().to_owned()),
                    display_name: None,
                    rate_limited: false,
                    windows: vec![AccountUsageWindow {
                        label: "5h window".to_owned(),
                        used_ratio: 0.42,
                        resets_at: Some("2026-12-26T10:00:00Z".to_owned()),
                        id: Some("5h".to_owned()),
                        duration_ms: Some(18_000_000),
                        scope: None,
                    }],
                    credits: None,
                })
            } else {
                Ok(AccountUsage::ReauthRequired {
                    reason: Some("not signed in".to_owned()),
                })
            }
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize tempdir");
    // macOS can take longer to validate a newly generated executable than
    // the login challenge deadline. Keep timing the interaction, using the system shell.
    let cli_path = PathBuf::from("/bin/sh");
    let script_path = root.join("fake-demo-cli.sh");
    let script = r#"#!/bin/sh
set -eu
if [ "${1:-}" = "auth" ] && [ "${2:-}" = "login" ]; then
  echo "Untrusted link: https://evil.attacker.invalid/phish"
  echo "Open https://auth.demo.example/oauth/authorize?state=1"
  echo "One-time code: ABCD-EFGH"
  echo "Paste the authorization code:"
  if [ "${DEMO_LOGIN_HANG:-0}" = "1" ]; then
    sleep 30
    exit 1
  fi
  IFS= read -r CODE || exit 1
  mkdir -p "${DEMO_RT_HOME}"
  case "$CODE" in
    SECRET-AUTH-CODE-777|CODE-DUP|CODE-REAUTH)
      printf "work@demo.example" > "${DEMO_RT_HOME}/who.txt"
      exit 0
      ;;
    *)
      exit 2
      ;;
  esac
fi
exit 1
"#;
    std::fs::write(&script_path, script).expect("write fake cli");

    let descriptor = Descriptor {
        id: Executor::new("demo-rt").expect("executor"),
        steer: false,
        resume: false,
        mcp_servers: false,
        tool_gate: false,
        provider_key: false,
        effort: false,
        instructions: false,
        file_scope: false,
        read_only: false,
        provider: false,
        usage_per_request: false,
        subscription: true,
        images: false,
        skills: false,
        search: false,
        search_capability: None,
        accounts: Some(AccountConfig {
            config_dir_env: "DEMO_RT_HOME".to_owned(),
            keychain_service_prefix: None,
            login_args: vec![
                script_path.to_str().unwrap().to_owned(),
                "auth".to_owned(),
                "login".to_owned(),
            ],
            login_origins: vec!["https://auth.demo.example".to_owned()],
            usage_probe: true,
        }),
        prepare_input: false,
        only_without_asking: false,
    };

    let (sign, host_keys) = generate_host_keys();
    let tenant = TenantId::new("tenant-m4-13-interactive").expect("tenant");
    let cfg = PersonalHostConfig::new(root.clone(), "boki-desktop", tenant)
        .with_account_descriptors(vec![descriptor.clone()])
        .with_runtime_source(RuntimeSource::Candidates(vec![Candidate {
            brain: Arc::new(DemoAccountRuntime {
                descriptor,
                cli_path: cli_path.clone(),
            }),
            executable: Some(cli_path),
        }]));
    let bridge = PersonalHostBridge::open(cfg, host_keys, sign, Box::new(MemorySecrets::default()))
        .expect("open bridge");
    let mut desktop_rx = bridge.subscribe_desktop_changes();

    // 1. Start interactive login and verify untrusted link is dropped while allowlisted link + code appear.
    bridge
        .start_account_login("demo-rt", None, Some("Work Team"))
        .await
        .expect("start login");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if let HostAccountLoginSnapshot::Running {
                url,
                user_code,
                needs_code,
                ..
            } = &snap.account_login
                && url.is_some()
                && user_code.is_some()
                && *needs_code
            {
                assert_eq!(
                    url.as_deref(),
                    Some("https://auth.demo.example/oauth/authorize?state=1")
                );
                assert_eq!(user_code.as_deref(), Some("ABCD-EFGH"));
                return;
            }
            desktop_rx.changed().await.expect("desktop change");
        }
    })
    .await
    .expect("challenge should be surfaced");

    // 2. Submit one-time code, confirm zero leakage, and verify committed account + label.
    bridge
        .submit_account_login_code("SECRET-AUTH-CODE-777")
        .expect("submit code");
    let acct_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            assert!(
                !format!("{snap:?}").contains("SECRET-AUTH-CODE-777"),
                "raw authorization code leaked into HostUiSnapshot"
            );
            if let HostAccountLoginSnapshot::Completed { account_id, .. } = &snap.account_login {
                let managed = snap
                    .accounts
                    .iter()
                    .find(|a| !a.is_default && a.id == *account_id)
                    .expect("registered managed account");
                assert_eq!(managed.display_name, "Work Team");
                assert!(managed.active);
                assert!(!managed.verification_required);
                return account_id.clone();
            }
            desktop_rx.changed().await.expect("desktop change");
        }
    })
    .await
    .expect("login should complete and register account");

    // 3. Probe quota on managed account and system default.
    let managed_quota = bridge
        .probe_account_quota("demo-rt", Some(&acct_id))
        .await
        .expect("managed quota");
    let boki_app::quota::SignIn::In { subscription, .. } = managed_quota.quota.sign_in else {
        panic!("{:?}", managed_quota.quota);
    };
    assert!(subscription);
    let usage = managed_quota.quota.usage().expect("figures");
    assert_eq!(usage.plan.as_deref(), Some("Pro"));
    let window = &usage.windows[0];
    assert_eq!(window.label, "5h window");
    assert_eq!(
        window.used.map(|used| used.percent()).as_deref(),
        Some("42")
    );
    assert!(!managed_quota.verification_required);

    let default_quota = bridge
        .probe_account_quota("demo-rt", None)
        .await
        .expect("default quota");
    assert_eq!(default_quota.quota.sign_in, boki_app::quota::SignIn::Out);
    assert_eq!(
        default_quota.quota.answer,
        boki_app::quota::Answer::SignInNeeded
    );
    assert!(default_quota.verification_required);

    let quota_snap = bridge.snapshot().await.expect("quota snapshot");
    assert!(quota_snap.accounts.iter().any(|a| {
        a.is_default
            && a.runtime == "demo-rt"
            && a.verification_required
            && a.quota.last.as_ref() == Some(&default_quota.quota)
    }));

    // 4. Duplicate account login fails closed and cleans up its pending directory.
    bridge
        .start_account_login("demo-rt", None, Some("Duplicate"))
        .await
        .expect("start dup login");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if let HostAccountLoginSnapshot::Running { needs_code, .. } = &snap.account_login
                && *needs_code
            {
                return;
            }
            desktop_rx.changed().await.expect("desktop change");
        }
    })
    .await
    .expect("dup challenge");
    bridge
        .submit_account_login_code("CODE-DUP")
        .expect("submit dup code");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if let HostAccountLoginSnapshot::Failed { message, .. } = &snap.account_login {
                assert!(message.contains("already registered"), "got: {message}");
                assert_eq!(
                    snap.accounts.iter().filter(|a| !a.is_default).count(),
                    1,
                    "duplicate login must not leave a second managed account"
                );
                return;
            }
            desktop_rx.changed().await.expect("desktop change");
        }
    })
    .await
    .expect("duplicate login should fail");
    let demo_dirs = std::fs::read_dir(root.join("device/accounts/demo-rt"))
        .expect("read demo-rt dir")
        .count();
    assert_eq!(
        demo_dirs, 1,
        "pending duplicate directory must be discarded"
    );

    // 5. Cancel an in-flight login and confirm state resets to Idle.
    bridge
        .start_account_login("demo-rt", None, None)
        .await
        .expect("start cancel login");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if matches!(
                snap.account_login,
                HostAccountLoginSnapshot::Running { url: Some(_), .. }
            ) {
                return;
            }
            desktop_rx.changed().await.expect("desktop change");
        }
    })
    .await
    .expect("cancel login challenge");
    assert!(bridge.cancel_account_login());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if snap.account_login == HostAccountLoginSnapshot::Idle {
                return;
            }
            desktop_rx.changed().await.expect("desktop change");
        }
    })
    .await
    .expect("cancelled login should reset to Idle");

    // 6. Re-authenticate the existing account -> Updated, active & verified.
    bridge
        .start_account_login("demo-rt", Some(&acct_id), None)
        .await
        .expect("start reauth");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if let HostAccountLoginSnapshot::Running { needs_code, .. } = &snap.account_login
                && *needs_code
            {
                return;
            }
            desktop_rx.changed().await.expect("desktop change");
        }
    })
    .await
    .expect("reauth challenge");
    bridge
        .submit_account_login_code("CODE-REAUTH")
        .expect("submit reauth code");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snap = bridge.snapshot().await.expect("snapshot");
            if let HostAccountLoginSnapshot::Completed {
                account_id,
                summary,
                ..
            } = &snap.account_login
            {
                assert_eq!(account_id, &acct_id);
                assert!(summary.contains("Signed in"), "got: {summary}");
                let managed = snap
                    .accounts
                    .iter()
                    .find(|a| a.id == acct_id)
                    .expect("reauthenticated account");
                assert!(managed.active);
                assert!(!managed.verification_required);
                return;
            }
            desktop_rx.changed().await.expect("desktop change");
        }
    })
    .await
    .expect("reauth should complete");

    bridge.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bbs_independent_bot_delivery_and_chief() {
    use boki_app::board::{BoardAction::*, TopicPostKind};
    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().unwrap();
    let cfg = real_host_config(&tmp.path().canonicalize().unwrap()).await;
    let host = open_real_host(cfg.clone());
    host.bootstrap_host().await.unwrap();
    let mock = MockOpenAiServer::start("bbs-local");
    host.save_provider(
        "local-openai",
        "openai-chat",
        &format!("http://127.0.0.1:{}/v1", mock.port),
        "gpt-4.1-mini",
        "bbs-local",
    )
    .unwrap();

    for (id, name) in [
        ("old", "Previous"),
        ("new", "New"),
        ("sales", "Sales"),
        ("cost", "Cost"),
    ] {
        host.board_action(Bot {
            id: id.into(),
            name: name.into(),
            instructions: format!("{name} desk"),
            edit: false,
        })
        .await
        .unwrap();
    }
    host.board_action(Channel {
        id: "team".into(),
        name: "Team".into(),
        announcement: "Profit analysis".into(),
    })
    .await
    .unwrap();
    host.board_action(Chief {
        channel: None,
        bot: Some("boki".into()),
    })
    .await
    .unwrap();
    host.save_provider_draft(
        &ProviderDraft {
            name: "fact-local".into(),
            protocol: "openai-chat".into(),
            base_url: format!("http://127.0.0.1:{}/v1", mock.port),
            model: "gpt-4o-mini".into(),
            answer_limit: "1024".into(),
            ..ProviderDraft::default()
        },
        "bbs-local",
    )
    .unwrap();
    for id in ["sales", "cost", "new"] {
        host.board_action(Manage(boki_app::board::Control::Model {
            bot: id.into(),
            provider: Some("local-openai".into()),
        }))
        .await
        .unwrap();
        host.board_action(Manage(boki_app::board::Control::SpecialistModel {
            bot: id.into(),
            provider: Some("fact-local".into()),
        }))
        .await
        .unwrap();
    }
    host.save_provider(
        "chat-local",
        "openai-chat",
        &format!("http://127.0.0.1:{}/v1", mock.port),
        "gpt-4.1",
        "bbs-local",
    )
    .unwrap();
    host.board_action(Manage(boki_app::board::Control::Model {
        bot: "new".into(),
        provider: Some("chat-local".into()),
    }))
    .await
    .unwrap();
    host.board_action(Manage(boki_app::board::Control::LeadModel {
        bot: "new".into(),
        choice: Some(boki_app::board::LeadModel {
            provider: "local-openai".into(),
            low_effort: true,
        }),
    }))
    .await
    .unwrap();
    let action = Post {
        channel: "team".into(),
        topic: None,
        action: "profit".into(),
        text: "Margin analysis @sales".into(),
        targets: vec!["old".into()],
        pinned: false,
        budget: None,
    };
    let topic = host.board_action(action.clone()).await.unwrap();
    assert_eq!(host.board_action(action).await.unwrap(), topic);
    let open = |bot: &str| OpenThread {
        bot: bot.into(),
        title: "Independent work".into(),
        request: format!("work-{bot}"),
    };
    let sales_work = host.board_action(open("sales")).await.unwrap();
    let other_work = host.board_action(open("cost")).await.unwrap();
    assert_ne!(sales_work, other_work);
    assert_eq!(host.board_action(open("sales")).await.unwrap(), sales_work);
    let mut reassigned = false;
    let mut asked = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(80);
    loop {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let snap = host.snapshot().await.unwrap();
        for p in &snap.pending_approvals {
            assert_eq!(p.bot_id, "boki");
            host.decide_thread_approval(&p.thread_id, &p.approval_id, true, "Approve once")
                .await
                .unwrap();
        }
        let board = &snap.board;
        let t = &board.topics[0];
        if tokio::time::Instant::now() >= deadline {
            let guard = mock.requests.lock().unwrap();
            panic!(
                "requests {} tools {:?} bots {:?} board {:?} messages {:?}",
                guard.len(),
                guard.last().map(extract_tool_names),
                snap.threads
                    .iter()
                    .map(|t| (&t.id, &t.subtitle))
                    .collect::<Vec<_>>(),
                board.posts,
                snap.messages.iter().map(|m| &m.text).collect::<Vec<_>>()
            );
        }
        if !reassigned
            && mock
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| r["messages"].to_string().contains("Previous desk"))
        {
            host.board_action(Lead {
                topic: topic.clone(),
                bot: "new".into(),
                revision: t.lead_revision,
            })
            .await
            .unwrap();
            reassigned = true;
        }
        if reassigned
            && !asked
            && board.posts.len() == 5
            && board
                .posts
                .iter()
                .any(|p| p.delivered && p.kind == TopicPostKind::Synthesis)
        {
            assert_eq!(board.inbox.len(), 1);
            assert_eq!(board.inbox[0].bot.as_str(), "new");
            assert_eq!(
                board.inbox[0].attention,
                byok_bot_collaboration::rules::Attention::L1
            );
            let root = &t
                .bot_roots
                .iter()
                .find(|(bot, _)| bot.as_str() == "cost")
                .unwrap()
                .1[0];
            let turn = host
                .turns()
                .bots()
                .turn(host.tenant_id(), root)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                turn.authority,
                byok_bot_collaboration::rules::Authority::Bot
            );
            let published = board
                .posts
                .iter()
                .filter(|p| p.delivered && p.kind == TopicPostKind::Synthesis)
                .collect::<Vec<_>>();
            assert_eq!(published.len(), 1);
            assert_eq!(
                (&*published[0].author, &*published[0].text),
                ("new", "Margin is 28.")
            );
            assert!(
                board
                    .posts
                    .iter()
                    .any(|p| p.author == "old" && !p.delivered)
            );
            assert_eq!(board.posts[0].bot_calls_used, 1);
            assert!(snap.messages.iter().all(|m| m.thread_id != "thread-main"));
            host.save_provider(
                "brief-local",
                "openai-chat",
                &format!("http://127.0.0.1:{}/v1", mock.port),
                "gpt-4.1",
                "bbs-local",
            )
            .unwrap();
            host.board_action(Manage(boki_app::board::Control::ChiefModel {
                bot: "boki".into(),
                provider: Some("brief-local".into()),
            }))
            .await
            .unwrap();
            host.submit_owner_message(
                "thread-main",
                "chief-status",
                None,
                "Show the latest report",
                byok_remote::now_unix_ms(),
            )
            .await
            .unwrap();
            asked = true;
        }
        if asked
            && snap
                .messages
                .iter()
                .any(|m| m.text.contains("Chief reviewed board"))
        {
            let requests = mock.requests.lock().unwrap();
            let lead = requests
                .iter()
                .find(|r| {
                    r["messages"][0]["content"]
                        .as_str()
                        .is_some_and(|s| s.contains("New desk"))
                })
                .unwrap();
            let policy = lead["messages"][0]["content"].as_str().unwrap();
            assert!(policy.contains("[Boki board]"));
            assert!(!policy.contains("Revenue is 45") && !policy.contains("Cost is 17"));
            let input = lead["messages"][1]["content"].as_str().unwrap();
            for (bot, report) in [("sales", "Revenue is 45"), ("cost", "Cost is 17")] {
                assert!(input.lines().any(|line| {
                    line.contains(&format!("Specialist report from {bot} [post "))
                        && line.contains(report)
                        && line.contains("(data)")
                        && !line.contains("[Boki board]")
                }));
            }
            assert_eq!(
                board
                    .agents
                    .iter()
                    .find(|a| a.id == "new")
                    .unwrap()
                    .instructions,
                "New desk"
            );
            let last = requests.last().unwrap();
            let system = last["messages"][0]["content"].as_str().unwrap();
            assert_eq!(last["model"], "gpt-4.1");
            assert_eq!(lead["model"], "gpt-4.1-mini");
            assert_eq!(lead["reasoning_effort"], "low");
            assert_eq!(lead["max_tokens"], 8192);
            assert!(policy.contains("[Boki brief synthesis]"));
            assert!(last.get("reasoning_effort").is_none());
            for name in ["Sales desk", "Cost desk"] {
                let request = requests
                    .iter()
                    .find(|r| {
                        r["messages"][0]["content"]
                            .as_str()
                            .is_some_and(|s| s.contains(name))
                    })
                    .unwrap();
                assert_eq!(request["model"], "gpt-4o-mini");
                assert_eq!(request["max_tokens"], 1024);
                assert!(request.get("reasoning_effort").is_none());
            }
            assert!(system.contains("[Boki Chief]") && !system.contains("Margin is 28."));
            assert!(
                !last["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["role"] == "user" && m.to_string().contains("[Boki Chief]"))
            );
            let calls = last["messages"].to_string();
            assert!(
                calls.contains("bbs_search")
                    && calls.contains("bbs_inspect")
                    && calls.contains("Margin is 28."),
                "tools {:?} {:?}",
                extract_tool_names(last),
                last["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|m| m["role"] == "tool")
                    .collect::<Vec<_>>()
            );
            break;
        }
    }
    host.shutdown().await;
    drop(host);
    let again = open_real_host(cfg);
    again.bootstrap_host().await.unwrap();
    let board = again.snapshot().await.unwrap().board;
    assert_eq!(board.agents.len(), 5);
    assert_eq!(board.automation.models["new"], "chat-local");
    assert_eq!(
        board.automation.lead_models["new"],
        boki_app::board::LeadModel {
            provider: "local-openai".into(),
            low_effort: true
        }
    );
    let threads = again.snapshot().await.unwrap().threads;
    for (name, id) in [("Sales", sales_work), ("Cost", other_work)] {
        assert!(
            threads
                .iter()
                .any(|t| t.id == id && !t.is_main && t.title.contains(name))
        );
    }
    assert_eq!(board.posts.len(), 5);
    assert_eq!(board.topics[0].lead_bot_id.as_str(), "new");
    again
        .board_action(Chief {
            channel: None,
            bot: Some("cost".into()),
        })
        .await
        .unwrap();
    again
        .board_action(Chief {
            channel: None,
            bot: None,
        })
        .await
        .unwrap();
    again
        .board_action(Standing {
            id: "old".into(),
            standing: byok_bot_collaboration::rules::Standing::Archived,
        })
        .await
        .unwrap();
    let snap = again.snapshot().await.unwrap();
    assert!(snap.board.chiefs.iter().all(|c| c.bot_id.is_none()));
    assert!(!snap.threads.iter().any(|t| t.id == "main-old"));
    assert!(snap.threads.iter().any(|t| t.id == "main-new"));
    assert!(snap.board.posts.iter().any(|p| p.author == "old"));
    again.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Requires an explicitly selected local OpenAI-compatible model and port"]
async fn local_model_team() {
    use boki_app::board::{BoardAction::*, TopicPostKind};
    let model = std::env::var("BOKI_LOCAL_MODEL").unwrap();
    let port = std::env::var("BOKI_LOCAL_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    // "revenue,cost". Rounds with other figures show that no answer is tied to one sum.
    let figures = std::env::var("BOKI_FIGURES").unwrap_or_else(|_| "63,19".into());
    let (revenue, cost) = figures.split_once(',').unwrap();
    let profit = revenue.parse::<u32>().unwrap() - cost.parse::<u32>().unwrap();
    let profit = profit.to_string();
    let tmp = TempDir::new().unwrap();
    let cfg=real_host_config(&tmp.path().canonicalize().unwrap()).await.with_bot_instructions("You are Chief. Report only the board's latest delivered profit in one sentence from the attached delta. No other work is needed. /no_think");
    let host = open_real_host(cfg);
    host.bootstrap_host().await.unwrap();
    host.save_provider(
        "local-openai",
        "openai-chat",
        &format!("http://127.0.0.1:{port}/v1"),
        &model,
        "local-only",
    )
    .unwrap();
    let mut members = vec![];
    for (id, instructions) in [
        (
            "editor",
            "You are Topic Lead. Use the specialist replies in the evidence. Write a labeled statement with the word profit and its value first, then labeled revenue and cost.",
        ),
        (
            "sales",
            &*format!(
                "You are the revenue specialist. The recorded revenue is {revenue}. Report ONLY that revenue."
            ),
        ),
        (
            "cost",
            &*format!(
                "You are the cost specialist. Recorded cost is {cost}. Report ONLY that cost."
            ),
        ),
    ] {
        host.board_action(Bot{id:id.into(),name:id.into(),instructions:format!("{instructions} This is a direct fact question. Answer from what you know in a single sentence. /no_think"),edit:false}).await.unwrap();
        members.push(id.to_string());
    }
    if let Ok(model) = std::env::var("BOKI_CHIEF_MODEL") {
        use boki_app::board::Control;
        host.save_provider(
            "reporter",
            "openai-chat",
            &format!("http://127.0.0.1:{port}/v1"),
            &model,
            "local-only",
        )
        .unwrap();
        for bot in members.iter().map(String::as_str).chain(["boki"]) {
            let profile = if bot == "boki" {
                "reporter"
            } else {
                "local-openai"
            };
            host.board_action(Manage(Control::Model {
                bot: bot.into(),
                provider: Some(profile.into()),
            }))
            .await
            .unwrap();
        }
        assert_eq!(
            host.snapshot().await.unwrap().board.automation.models["boki"],
            "reporter"
        );
    }
    host.board_action(Channel {
        id: "team".into(),
        name: "Analysis".into(),
        announcement: String::new(),
    })
    .await
    .unwrap();
    host.board_action(Chief {
        channel: None,
        bot: Some("boki".into()),
    })
    .await
    .unwrap();
    if let Ok(brief) = std::env::var("BOKI_DELTA_MODEL") {
        use boki_app::board::Control;
        // Ollama overrides the sampling settings of a model on its Chat endpoint when the
        // request names none. Its Messages endpoint keeps them.
        let (protocol, base) = if std::env::var_os("BOKI_BRIEF_MESSAGES").is_some() {
            ("anthropic-messages", format!("http://127.0.0.1:{port}"))
        } else {
            ("openai-chat", format!("http://127.0.0.1:{port}/v1"))
        };
        host.save_provider_draft(
            &ProviderDraft {
                name: "brief-local".into(),
                protocol: protocol.into(),
                base_url: base.clone(),
                model: brief.clone(),
                answer_limit: std::env::var("BOKI_ANSWER_LIMIT").unwrap_or_default(),
                ..ProviderDraft::default()
            },
            "local-only",
        )
        .unwrap();
        for bot in members.iter().map(String::as_str).chain(["boki"]) {
            host.board_action(Manage(Control::Model {
                bot: bot.into(),
                provider: Some("local-openai".into()),
            }))
            .await
            .unwrap();
        }
        host.board_action(Manage(Control::ChiefModel {
            bot: "boki".into(),
            provider: Some("brief-local".into()),
        }))
        .await
        .unwrap();
        if std::env::var_os("BOKI_SPECIALIST_FAST").is_some() {
            for bot in &members {
                host.board_action(Manage(Control::SpecialistModel {
                    bot: bot.clone(),
                    provider: Some("brief-local".into()),
                }))
                .await
                .unwrap();
            }
        }
        if let Ok(name) = std::env::var("BOKI_LEAD_PROFILE") {
            let provider = match name.as_str() {
                "thinking" => "local-openai",
                "brief" => "brief-local",
                _ => panic!("unknown lead profile"),
            };
            host.board_action(Manage(Control::LeadModel {
                bot: "editor".into(),
                choice: Some(boki_app::board::LeadModel {
                    provider: provider.into(),
                    low_effort: std::env::var_os("BOKI_LEAD_LOW").is_some(),
                }),
            }))
            .await
            .unwrap();
        }
        let config = host.snapshot().await.unwrap().board.automation;
        assert_eq!(config.models["boki"], "local-openai");
        assert_eq!(config.chief_models["boki"], "brief-local");
    }
    host.board_action(Post{channel:"team".into(),topic:None,action:"earnings".into(),text:"What figures do you know for this quarter? Specialists, give only your own figure. Lead, give revenue minus cost from both reports. One line from memory, no other tasks or tools. /no_think".into(),targets:members,pinned:false,budget:None}).await.unwrap();
    let mut n = 0;
    let mut asked = false;
    let start = tokio::time::Instant::now();
    let deadline = start + Duration::from_secs(210);
    loop {
        tokio::time::sleep(Duration::from_millis(400)).await;
        let snap = host.snapshot().await.unwrap();
        let board = &snap.board;
        for p in board.posts.iter().skip(n) {
            eprintln!(
                "{} {} {:?} published={} elapsed={:.2}s",
                p.seq,
                p.author,
                p.kind,
                p.delivered,
                start.elapsed().as_secs_f32()
            );
        }
        n = board.posts.len();
        if let Some(request) = snap.pending_approvals.first() {
            panic!(
                "ToolGate waiting for owner in {} after {:.2}s. No decision made. Requested action: {}",
                request.thread_id,
                start.elapsed().as_secs_f32(),
                request.target
            );
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "210s deadline reached, waiting for {}, posts={n}",
            if asked { "Chief" } else { "team synthesis" }
        );
        if !asked
            && let Some(p) = board
                .posts
                .iter()
                .find(|p| p.kind == TopicPostKind::Synthesis && p.delivered)
        {
            assert!(
                board
                    .posts
                    .iter()
                    .any(|p| p.author == "sales" && p.text.contains(revenue))
            );
            assert!(
                board
                    .posts
                    .iter()
                    .any(|p| p.author == "cost" && p.text.contains(cost))
            );
            eprintln!("Lead: {}", p.text);
            assert!(p.text.contains(&profit), "{}", p.text);
            asked = true;
            host.submit_owner_message("thread-main","review",None,"Chief, what was the reported profit? Answer with the number from the BBS update. /no_think",byok_remote::now_unix_ms()).await.unwrap();
        }
        if asked
            && let Some(answer) = snap
                .messages
                .iter()
                .find(|m| m.thread_id == "thread-main" && m.author_kind == "assistant")
        {
            eprintln!("Chief answered in {:.2}s", start.elapsed().as_secs_f32());
            eprintln!("Chief: {}", answer.text);
            assert!(answer.text.contains(&profit));
            break;
        }
    }
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn messaging_local_owner_roundtrip() {
    use boki_app::board::{BoardAction, Control};
    use boki_app::bridge::MemorySecrets;
    use byok_bot_collaboration::{PersonId, ThreadId, messaging::*, rules::Coalesce};
    struct Sink(tokio::sync::mpsc::UnboundedSender<String>);
    #[async_trait::async_trait]
    impl Platform for Sink {
        async fn send(&self, m: Outgoing<'_>) -> Sent {
            let To::Push { target } = m.to else {
                panic!("Expected push")
            };
            let route: boki_app::board::messaging::FeishuRoute =
                serde_json::from_str(target).unwrap();
            assert_eq!(route.recipient, "ou_isolated");
            assert_eq!(route.owner, "ou_local");
            assert_eq!(route.app_id, "fixture");
            let Content::Answer { text } = m.content else {
                panic!("not a final answer")
            };
            self.0.send(text.to_string()).unwrap();
            Sent::Taken {
                message: "local-message".into(),
            }
        }
        async fn find(&self, _: &byok_kernel::TenantId, _: &str, _: &str) -> Found {
            Found::Unknown
        }
    }
    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().unwrap();
    let cfg = real_host_config(&tmp.path().canonicalize().unwrap())
        .await
        .with_bot_instructions("Cost desk");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    use byok_device::identity::Secrets;
    use byok_platform::key_store::KeyStoreError;
    use std::sync::atomic::{AtomicBool, Ordering};
    #[derive(Clone, Default)]
    struct Isolated {
        inner: MemorySecrets,
        locked: Arc<AtomicBool>,
        written: Arc<std::sync::Mutex<Option<String>>>,
    }
    impl Secrets for Isolated {
        fn read(&self, name: &str) -> Result<Option<Vec<u8>>, KeyStoreError> {
            self.inner.read(name)
        }
        fn write(&self, name: &str, data: &[u8]) -> Result<(), KeyStoreError> {
            if name.starts_with("boki.push.") {
                self.written.lock().unwrap().replace(name.into());
            }
            self.inner.write(name, data)
        }
        fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
            if self.locked.load(Ordering::SeqCst) {
                return Err(KeyStoreError::NeedsUser);
            }
            self.inner.delete(name)
        }
    }
    let isolated = Isolated::default();
    let (key, keys) = boki_app::bridge::load_or_generate_host_keys(&isolated).unwrap();
    let host = PersonalHostBridge::open_with_platform(
        cfg.clone(),
        keys,
        key,
        Box::new(isolated.clone()),
        Arc::new(Sink(tx.clone())),
    )
    .unwrap();
    host.bootstrap_host().await.unwrap();
    let mock = MockOpenAiServer::start("bbs-local");
    host.save_provider(
        "local-openai",
        "openai-chat",
        &format!("http://127.0.0.1:{}/v1", mock.port),
        "gpt-4.1-mini",
        "bbs-local",
    )
    .unwrap();
    let route = |recipient| {
        BoardAction::Manage(Control::Feishu {
            bot: "boki".into(),
            recipient,
        })
    };
    host.board_action(route(Some(boki_app::board::messaging::FeishuRoute {
        recipient: "ou_isolated".into(),
        owner: "ou_local".into(),
        app_id: "fixture".into(),
    })))
    .await
    .unwrap();
    let messaging = host.messaging();
    let incoming = Incoming {
        platform: "feishu".into(),
        message: "question01".into(),
        thread: ThreadId::new("thread-main").unwrap(),
        group: None,
        sender: Sender::Person(PersonId::new("owner").unwrap()),
        text: "What is the cost?".into(),
        quoted: vec![],
        reply: None,
    };
    let receive = || {
        messaging.receive(
            host.turns(),
            host.tenant_id(),
            incoming.clone(),
            Coalesce::new(10_000, 8, 1024, 32_768).unwrap(),
        )
    };
    let first = receive().await.unwrap();
    assert!(matches!(first, Heard::Turn(_)));
    assert_eq!(first, receive().await.unwrap());
    let delivered = tokio::time::timeout(Duration::from_secs(30), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(delivered.contains("Cost is 17."));
    host.board_action(route(None)).await.unwrap();
    let snapshot = host.snapshot().await.unwrap();
    assert!(snapshot.board.automation.routes.is_empty());
    assert_eq!(snapshot.board.automation.deliveries["boki"].len(), 1);
    use boki_app::board::messaging::{Robot, Service};
    host.board_action(BoardAction::Manage(Control::Robot {
        bot: "boki".into(),
        config: Robot {
            service: Service::WeCom,
            account: "fixture".into(),
            recipient: "fixture".into(),
            secret: zeroize::Zeroizing::new("test-only".into()),
        },
    }))
    .await
    .unwrap();
    let slot = isolated.written.lock().unwrap().clone().unwrap();
    isolated.locked.store(true, Ordering::SeqCst);
    assert!(host.board_action(route(None)).await.is_err());
    assert!(
        host.snapshot()
            .await
            .unwrap()
            .board
            .automation
            .routes
            .is_empty()
    );
    assert!(isolated.read(&slot).unwrap().is_some());
    host.shutdown().await;
    drop(messaging);
    drop(host);
    isolated.locked.store(false, Ordering::SeqCst);
    let (key, keys) = boki_app::bridge::load_or_generate_host_keys(&isolated).unwrap();
    let reopened = PersonalHostBridge::open_with_platform(
        cfg,
        keys,
        key,
        Box::new(isolated.clone()),
        Arc::new(Sink(tx)),
    )
    .unwrap();
    reopened.bootstrap_host().await.unwrap();
    assert!(isolated.read(&slot).unwrap().is_none());
    reopened.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn next_prompt_preference_only_changes_trusted_instructions() {
    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().unwrap();
    let cfg = real_host_config(&tmp.path().canonicalize().unwrap())
        .await
        .with_bot_instructions("Review my notes faithfully.");
    let host = open_real_host(cfg);
    host.bootstrap_host().await.unwrap();
    let mock = MockOpenAiServer::start("bbs-local");
    host.save_provider(
        "local-openai",
        "openai-chat",
        &format!("http://127.0.0.1:{}/v1", mock.port),
        "gpt-4.1-mini",
        "bbs-local",
    )
    .unwrap();
    for (idx, enabled) in [true, false].into_iter().enumerate() {
        host.set_suggestions(enabled).await.unwrap();
        let snap = host.snapshot().await.unwrap();
        assert_eq!(
            snap.board
                .agents
                .iter()
                .find(|a| a.id == "boki")
                .unwrap()
                .instructions,
            "Review my notes faithfully."
        );
        let start = mock.requests.lock().unwrap().len();
        let text = format!("Review my note number {idx}");
        host.submit_owner_message(
            "thread-main",
            &format!("note-{idx}"),
            None,
            &text,
            byok_remote::now_unix_ms(),
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(50), async {
            loop {
                let s = host.snapshot().await.unwrap();
                let main = s.threads.iter().find(|t| t.id == "thread-main").unwrap();
                // The transcript and thread summary are read separately. A reply can
                // already be visible in the snapshot that still reports a running turn.
                if main.status_slug == "idle"
                    && s.messages
                        .iter()
                        .filter(|m| m.author_kind == "assistant" && m.thread_id == "thread-main")
                        .count()
                        > idx
                {
                    assert!(s.messages.iter().any(|m| m.text == text));
                    assert_eq!(main.subtitle, "Reviewed.");
                    assert_eq!(
                        s.messages
                            .iter()
                            .rev()
                            .find(|m| m.author_kind == "assistant")
                            .unwrap()
                            .text
                            .contains("<!-- next:"),
                        enabled
                    );
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        if enabled {
            let profile = host
                .turns()
                .profile(
                    host.tenant_id(),
                    &byok_bot_collaboration::BotId::new("boki").unwrap(),
                )
                .await
                .unwrap()
                .unwrap();
            let verbatim = profile.instructions;
            let edit = boki_app::board::BoardAction::Bot {
                id: "verbatim".into(),
                name: "Keeper".into(),
                instructions: verbatim.clone(),
                edit: false,
            };
            host.board_action(edit).await.unwrap();
            let snapshot = host.snapshot().await.unwrap();
            assert_eq!(
                snapshot
                    .board
                    .agents
                    .iter()
                    .find(|a| a.id == "verbatim")
                    .unwrap()
                    .instructions,
                verbatim
            );
        }
        let requests = mock.requests.lock().unwrap();
        let messages = requests[start]["messages"].as_array().unwrap();
        let system = messages
            .iter()
            .filter(|m| matches!(m["role"].as_str(), Some("system" | "developer")))
            .map(|m| m["content"].to_string())
            .collect::<String>();
        assert!(system.contains("Review my notes faithfully."));
        assert_eq!(system.matches("<!-- next:").count(), usize::from(enabled));
        assert!(
            messages
                .iter()
                .any(|m| m["role"] == "user" && m["content"].to_string().contains(&text))
        );
        assert!(
            !messages.iter().any(
                |m| m["role"] == "user" && m["content"].to_string().contains("[Boki composer]")
            )
        );
    }
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn an_answer_cut_at_its_limit_fails_the_turn() {
    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().unwrap();
    let cfg = real_host_config(&tmp.path().canonicalize().unwrap()).await;
    let host = open_real_host(cfg);
    host.bootstrap_host().await.unwrap();
    let mock = MockOpenAiServer::start("bbs-local");
    let save = |limit: &str| {
        host.save_provider_draft(
            &ProviderDraft {
                name: "local-openai".into(),
                protocol: "openai-chat".into(),
                base_url: format!("http://127.0.0.1:{}/v1", mock.port),
                model: "gpt-4.1-mini".into(),
                answer_limit: limit.into(),
                ..ProviderDraft::default()
            },
            "bbs-local",
        )
    };
    for refused in ["0", "255", "32769", "many"] {
        assert!(save(refused).is_err(), "{refused}");
    }
    save("512").unwrap();
    // Saving the profile again without a limit keeps the one it has.
    save("").unwrap();
    let inbox = host.inbox_head().await.unwrap();
    host.submit_owner_message(
        "thread-main",
        "overrun",
        None,
        "Overrun the limit",
        byok_remote::now_unix_ms(),
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(50), async {
        loop {
            let snap = host.snapshot().await.unwrap();
            assert!(
                !snap
                    .messages
                    .iter()
                    .any(|m| m.delivery_note.is_none() && m.text.contains("Half of an ans"))
            );
            if let Some(m) = snap
                .messages
                .iter()
                .find(|m| m.delivery_note.as_deref() == Some("Failed"))
            {
                assert!(m.text.contains("length"), "{}", m.text);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let (inbox, changed) = host.inbox_since(inbox).await.unwrap();
    let [failed] = &changed[..] else {
        panic!("one entry for the failed turn: {changed:?}");
    };
    assert!(matches!(
        failed.subject,
        byok_bot_collaboration::rules::Subject::Failed { .. }
    ));
    assert_eq!(failed.thread.as_str(), "thread-main");
    assert_eq!(host.inbox_since(inbox).await.unwrap(), (inbox, vec![]));
    host.read_chat("thread-main").await.unwrap();
    assert_eq!(host.snapshot().await.unwrap().board.inbox, []);
    host.shutdown().await;
    let requests = mock.requests.lock().unwrap();
    assert!(requests.iter().all(|r| r["max_tokens"] == 512));
    assert_eq!(requests.len(), 1, "an exhausted budget is not spent again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "Compile with BOKI_MICROSOFT_CLIENT_ID=boki-isolated-test to exercise the optional Outlook build"]
async fn outlook_approved_account_and_read_only_calendar() {
    use boki_app::{
        board::{BoardAction, Control},
        bridge::{MemorySecrets, SharedSecrets, load_or_generate_host_keys},
    };
    use byok_device::identity::Secrets;
    use sha2::{Digest, Sha256};
    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().unwrap();
    let cfg = real_host_config(&tmp.path().canonicalize().unwrap()).await;
    let shared = SharedSecrets::new(Arc::new(MemorySecrets::default()));
    let (sign, keys) = load_or_generate_host_keys(&shared).unwrap();
    let client = "boki-isolated-test";
    assert_eq!(option_env!("BOKI_MICROSOFT_CLIENT_ID"), Some(client));
    let session = json!({"client":client,"subject":"local-user","email":"test@example.invalid","token":{"access_token":"test-only","token_type":"bearer","expires_in":3600},"expires":4102444800u64});
    shared
        .write(
            "boki.oauth.Outlook.v1",
            &serde_json::to_vec(&session).unwrap(),
        )
        .unwrap();
    let host = PersonalHostBridge::open(cfg, keys, sign, Box::new(shared)).unwrap();
    host.bootstrap_host().await.unwrap();
    let mock = MockOpenAiServer::start("bbs-local");
    host.save_provider(
        "local-openai",
        "openai-chat",
        &format!("http://127.0.0.1:{}/v1", mock.port),
        "gpt-4.1-mini",
        "bbs-local",
    )
    .unwrap();
    let attach = |url: String| {
        BoardAction::Manage(Control::Tool {
            bot: "boki".into(),
            id: "byok-desktop-outlook".into(),
            url,
            attach: true,
        })
    };
    assert!(host.board_action(attach("other".into())).await.is_err());
    use std::fmt::Write;
    let mut binding = String::new();
    for byte in Sha256::digest(json!([client, "local-user"]).to_string().as_bytes()) {
        write!(&mut binding, "{byte:02x}").unwrap();
    }
    host.board_action(attach(binding)).await.unwrap();
    let thread = host
        .board_action(BoardAction::OpenThread {
            bot: "boki".into(),
            title: "Mail".into(),
            request: "draft".into(),
        })
        .await
        .unwrap();
    host.submit_owner_message(
        &thread,
        "ask-draft",
        None,
        "Prepare a local Outlook draft",
        byok_remote::now_unix_ms(),
    )
    .await
    .unwrap();
    let card = tokio::time::timeout(Duration::from_secs(35), async {
        loop {
            let snap = host.snapshot().await.unwrap();
            if let Some(c) = snap
                .board
                .cards
                .iter()
                .find(|c| c.about.thread.as_str() == thread)
            {
                break c.clone();
            }
            tokio::time::sleep(Duration::from_millis(180)).await;
        }
    })
    .await
    .expect("Must present an approval card before writing a draft");
    let byok_bot_collaboration::rules::Proposal::Action(ref a) = card.proposal else {
        panic!("missing action")
    };
    assert_eq!(a.kind.action, "outlook_create_draft");
    assert!(!a.kind.repeatable);
    assert_eq!(
        serde_json::from_str::<Value>(&a.draft).unwrap()["subject"],
        "Review"
    );
    {
        let requests = mock.requests.lock().unwrap();
        let tools = extract_tool_names(&requests[0]);
        assert!(tools.iter().any(|s| s.ends_with("outlook_agenda")));
        assert!(!tools.iter().any(|s| s.ends_with("outlook_create_draft")));
    }
    host.board_action(BoardAction::Decide {
        card: card.id,
        shown: card.digest,
        approve: false,
    })
    .await
    .unwrap();
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn reports_use_scoped_sdk_actions_and_stale_edits_cannot_overwrite() {
    use boki_app::board::{
        BoardAction as Act,
        reports::{Change, Data},
    };
    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().unwrap();
    let cfg = real_host_config(&tmp.path().canonicalize().unwrap()).await;
    let host = open_real_host(cfg.clone());
    host.bootstrap_host().await.unwrap();
    let mock = MockOpenAiServer::start("bbs-local");
    host.save_provider(
        "local-openai",
        "openai-chat",
        &format!("http://127.0.0.1:{}/v1", mock.port),
        "gpt-4.1-mini",
        "bbs-local",
    )
    .unwrap();
    let thread = host
        .board_action(Act::OpenThread {
            bot: "boki".into(),
            title: "Report desk".into(),
            request: "report-work".into(),
        })
        .await
        .unwrap();
    let mut id = String::new();
    for rev in [1, 2] {
        let text = if rev == 1 {
            "Prepare a local report".to_owned()
        } else {
            format!("Revise local report {id}")
        };
        host.submit_owner_message(
            &thread,
            &format!("report-{rev}"),
            None,
            &text,
            byok_remote::now_unix_ms(),
        )
        .await
        .unwrap();
        let mut confirmed = false;
        tokio::time::timeout(Duration::from_secs(55), async {
            loop {
                let s = host.snapshot().await.unwrap();
                let t = s.threads.iter().find(|t| t.id == thread).unwrap();
                assert_ne!(t.status_slug, "blocked", "{}", t.subtitle);
                if let Some(approval) = s.pending_approvals.iter().find(|a| a.thread_id == thread) {
                    assert_eq!(rev, 2);
                    host.decide_thread_approval(
                        &thread,
                        &approval.approval_id,
                        true,
                        "Approve once",
                    )
                    .await
                    .unwrap();
                    tokio::time::sleep(Duration::from_millis(125)).await;
                    continue;
                }
                if !confirmed
                    && let Some(card) = s
                        .board
                        .cards
                        .iter()
                        .find(|c| c.about.thread.as_str() == thread)
                {
                    assert!(s.board.reports.items.iter().all(|r| r.rev < rev));
                    host.board_action(Act::Decide {
                        card: card.id.clone(),
                        shown: card.digest.clone(),
                        approve: true,
                    })
                    .await
                    .unwrap();
                    confirmed = true;
                }
                if confirmed
                    && let Some(r) = s.board.reports.items.iter().find(|r| r.rev == rev)
                    && t.active_turn_id.is_none()
                {
                    if rev == 1 {
                        id = r.id.clone()
                    } else {
                        assert_eq!(id, r.id);
                        assert_eq!(r.draft.markdown, "Revised findings");
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(125)).await;
            }
        })
        .await
        .expect("expected the approved report revision");
    }
    assert!(mock.requests.lock().unwrap().iter().any(|v| {
        v["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool" && m.to_string().contains("Initial findings"))
    }));
    let r = host.snapshot().await.unwrap().board.reports.items[0].clone();
    let mut draft = r.draft.clone();
    let path = tmp.path().canonicalize().unwrap().join("sales.csv");
    std::fs::write(&path, b"Name,Value\nDemo,42\nOther,1\n").unwrap();
    let data = Data::read_csv(&path).unwrap();
    assert_eq!(data.filtered("demo").rows.len(), 1);
    draft.data = Some(data);
    let save = Act::Report(Box::new(Change::Save {
        thread,
        id: id.clone(),
        origin: r.origin.clone(),
        base: 2,
        draft,
    }));
    host.board_action(save.clone()).await.unwrap();
    assert!(host.board_action(save).await.is_err());
    host.board_action(Act::Report(Box::new(Change::Pin {
        id: id.clone(),
        pinned: true,
    })))
    .await
    .unwrap();
    host.shutdown().await;
    drop(host);
    let host = open_real_host(cfg);
    host.bootstrap_host().await.unwrap();
    let lib = host.snapshot().await.unwrap().board.reports;
    assert_eq!(lib.items.len(), 1);
    assert_eq!(lib.items[0].rev, 3);
    assert_eq!(lib.pins["boki"], vec![id.clone()]);
    assert_eq!(lib.items[0].draft.data.as_ref().unwrap().rows.len(), 2);
    let change = |edit| Act::Report(Box::new(edit));
    host.board_action(change(Change::Dashboard {
        id: id.clone(),
        base: 3,
    }))
    .await
    .unwrap();
    let refresh = |base| {
        change(Change::Refresh {
            id: id.clone(),
            element: "table".into(),
            base,
        })
    };
    std::fs::write(&path, b"Invalid,Invalid\nDemo,999\n").unwrap();
    host.board_action(refresh(4)).await.unwrap();
    let failed = host.snapshot().await.unwrap().board.reports.items[0].clone();
    let layout = failed.layout.as_ref().unwrap();
    assert_eq!(layout.status()["table"], "failed");
    assert!(!failed.draft.render().contains("999"));
    assert!(layout.tables(&layout.defaults(), "").is_empty());
    std::fs::write(&path, b"Name,Value\nDemo,72\n").unwrap();
    assert!(host.board_action(refresh(4)).await.is_err());
    host.board_action(refresh(5)).await.unwrap();
    host.board_action(change(Change::EditBlock {
        id: id.clone(),
        base: 6,
        element: "body".into(),
        heading: String::new(),
        body: "Audit complete".into(),
    }))
    .await
    .unwrap();
    let ok = host.snapshot().await.unwrap().board.reports.items[0].clone();
    let layout = ok.layout.as_ref().unwrap();
    assert_eq!(layout.sources["s_csv"].attempts, 3);
    assert_eq!(layout.spec.element("views").unwrap().kind, "tabs");
    assert!(ok.draft.render().contains("Audit complete"));
    assert!(ok.draft.render().contains("72"));
    assert!(!ok.draft.render().contains("42"));
    host.board_action(refresh(7)).await.unwrap();
    assert!(host.board_action(refresh(8)).await.is_err());
    host.shutdown().await;
}

#[test]
fn dashboard_filters_and_atomic_patch_set() {
    use boki_app::board::reports::{
        Data,
        layout::{Layout, Patch},
        surface::Surface,
    };
    let doc:Layout=serde_json::from_value(json!({
        "schemaVersion":"dynamic_report.v2","root":"front","elements":[
         {"id":"front","type":"report_root","props":{"title":"Results","layout":"dashboard"},"children":["filters","grid","notes"]},
         {"id":"filters","type":"filter_bar","props":{"filters":[{"id":"region","label":"Region","defaultValue":"north","options":[{"value":"north","label":"North"},{"value":"south","label":"South"}]}]}},
         {"id":"grid","type":"grid","children":["summary","table"],"props":{"columns":2}},
         {"id":"summary","type":"section","props":{"heading":"Trends"},"children":["north","south"]},
         {"id":"north","type":"narrative","props":{"markdown":"North grew"},"visibleWhen":{"filter":"region","in":["north"]}},
         {"id":"south","type":"callout","props":{"title":"South","body":"Flat","tone":"caution"},"visibleWhen":{"filter":"region","in":["south"]}},
         {"id":"table","type":"table","props":{"sourceId":"s_a","columns":["Amount"]}},
         {"id":"notes","type":"narrative","props":{"markdown":"Draft"}}],
         "sources":[{"sourceId":"s_a","kind":"data_table","binding":{"widgetId":"w2"}}]})).unwrap();
    let sources = [
        (
            "w2".into(),
            Data::parse("North.csv".into(), b"Name,Amount\nDemo,17\n").unwrap(),
        ),
        (
            "w3".into(),
            Data::parse("South.csv".into(), b"Name,Amount\nDemo,31\n").unwrap(),
        ),
    ]
    .into();
    let base = Surface::admit(doc, None, &sources).unwrap();
    {
        use nsh_core::element::EngineContext;
        use nsh_core::prelude::*;
        use nsh_engine::EngineConfig;
        use nsh_testing::{Headless, windowed_root};
        struct ReportWindow;
        impl Component for ReportWindow {
            type Props = ();
            type Event = NoEvent;
            fn view(_: (), _: Scope<NoEvent>) -> impl IntoElement {
                let s = engine_context::<Surface>().unwrap();
                gen_ui_nsh::gen_ui_surface()
                    .bot_id("tester")
                    .item_key("doc")
                    .surface(Some(s.model("doc", "")))
                    .actions_enabled(false)
            }
        }
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(1200.), Points(1800.)),
            context: EngineContext::default().with(base.clone()),
            ..EngineConfig::new(windowed_root::<ReportWindow>())
        })
        .unwrap();
        app.wait_for("text:North grew").unwrap();
        assert!(app.shows("17") && !app.shows("Flat"));
        app.press("id:a2ui-doc-F_region-option-south").unwrap();
        app.wait_for("text:Flat").unwrap();
        assert!(!app.shows("North grew"));
    }
    let standard = base.project(&base.defaults(), "").render();
    assert!(
        standard.contains("North grew")
            && !standard.contains("Flat")
            && !standard.contains("Demo")
            && standard.contains("17")
    );
    let south = base
        .project(&[("region".into(), "south".into())].into(), "")
        .render();
    assert!(south.contains("Flat") && !south.contains("North grew"));
    let patch = |ops| {
        serde_json::from_value::<Patch>(json!({"reportId":"r","baseRev":1,"ops":ops}))
            .unwrap()
            .apply(&base.spec)
    };
    let invalid = patch(
        json!([{"op":"update_element","elementId":"notes","props":{"markdown":"discard"}},
       {"op":"remove_source","sourceId":"s_a"}]),
    );
    assert!(invalid.is_err());
    assert_eq!(base.spec.element("notes").unwrap().get("markdown"), "Draft");
    let spec=patch(json!([
      {"op":"remove_element","elementId":"table"},{"op":"remove_source","sourceId":"s_a"},
      {"op":"add_source","source":{"sourceId":"s_b","kind":"data_table","binding":{"widgetId":"w3"}}},
      {"op":"add_element","parentId":"grid","index":0,"element":{"id":"next","type":"data_block","props":{"sourceId":"s_b","emphasis":"primary"}}},
      {"op":"set_children","elementId":"front","children":["filters","notes","grid"]},
      {"op":"update_element","elementId":"notes","props":{"markdown":"Amount 31","citations":["s_b"]}}
    ])).unwrap();
    assert!(Surface::admit(spec.clone(), Some(&base), &Default::default()).is_err());
    let updated = Surface::admit(spec, Some(&base), &sources).unwrap();
    let output = updated.project(&updated.defaults(), "").render();
    assert!(output.contains("Amount 31") && !output.contains("17"));
    assert!(Surface::admit(base.spec.clone(), Some(&updated), &sources).is_err());
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_plugin_replays_the_pinned_mcp_request_after_restart() {
    use boki_app::board::{
        BoardAction as Act, Control,
        reports::{Change, Draft, plugin::Request},
    };
    use byok_device::plugins::{MCP_SCHEMA_1_1_0, PLUGIN_SCHEMA_1_1_0};
    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let cfg = real_host_config(&root).await;
    let host = open_real_host(cfg.clone());
    host.bootstrap_host().await.unwrap();
    let mock = MockOpenAiServer::start("local-plugin");
    let url = format!("http://127.0.0.1:{}/report-plugin", mock.port);
    let dir = root.join("table-plugin");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("plugin.json"),json!({"$schema":PLUGIN_SCHEMA_1_1_0,"name":"local-tables","version":"1.0.0","description":"Local table source"}).to_string()).unwrap();
    std::fs::write(dir.join("mcp.json"),json!({"$schema":MCP_SCHEMA_1_1_0,"mcpServers":{"tables":{"type":"streamable-http","url":url}}}).to_string()).unwrap();
    let diagnostics = host.install_plugin(&dir).unwrap();
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    host.board_action(Act::Manage(Control::Tool {
        bot: "boki".into(),
        id: "tables".into(),
        url: url.clone(),
        attach: true,
    }))
    .await
    .unwrap();
    assert!(
        host.snapshot()
            .await
            .unwrap()
            .board
            .reports
            .plugin_tools
            .is_empty()
    );
    host.allow_mcp_tool(&url, "totals").unwrap();
    let tools = host.snapshot().await.unwrap().board.reports.plugin_tools;
    let request = Request {
        target: tools[0].clone(),
        input: serde_json::from_value(
            json!({"desk":{"regions":["HK","TW"],"net":true,"round":null,"range":[1,9]}}),
        )
        .unwrap(),
        pointer: Some("/pages/0/net~1value~0".into()),
    };
    let id = String::from("bound");
    let action = |c| Act::Report(Box::new(c));
    let refresh = |base| {
        action(Change::Refresh {
            id: id.clone(),
            base,
            element: "table".into(),
        })
    };
    host.board_action(action(Change::Save {
        thread: "thread-main".into(),
        id: id.clone(),
        origin: None,
        base: 0,
        draft: Draft {
            title: "Portfolio".into(),
            markdown: "Recent results".into(),
            ..Default::default()
        },
    }))
    .await
    .unwrap();
    host.board_action(action(Change::AttachPlugin {
        id: id.clone(),
        base: 1,
        request: request.clone(),
    }))
    .await
    .unwrap();
    let before = host.snapshot().await.unwrap().board.reports.items[0].clone();
    assert!(before.draft.render().contains("73"));
    host.shutdown().await;
    drop(host);
    let host = open_real_host(cfg);
    host.bootstrap_host().await.unwrap();
    host.board_action(refresh(2)).await.unwrap();
    let failed = host.snapshot().await.unwrap().board.reports.items[0].clone();
    assert_eq!(failed.layout.as_ref().unwrap().status()["table"], "failed");
    assert!(host.board_action(refresh(2)).await.is_err());
    assert!(host.board_action(refresh(3)).await.is_err());
    assert_eq!(host.snapshot().await.unwrap().board.reports.items[0].rev, 3);
    host.board_action(refresh(3)).await.unwrap();
    let restored = host.snapshot().await.unwrap().board.reports.items[0].clone();
    assert!(restored.draft.render().contains("292"));
    assert_eq!(restored.rev, 4);
    let model = MockOpenAiServer::start("bbs-local");
    host.save_provider(
        "plugin-model",
        "openai-chat",
        &format!("http://127.0.0.1:{}/v1", model.port),
        "gpt-4.1-mini",
        "bbs-local",
    )
    .unwrap();
    let thread = host
        .board_action(Act::OpenThread {
            bot: "boki".into(),
            title: "Plugin snapshot".into(),
            request: "run-data".into(),
        })
        .await
        .unwrap();
    host.submit_owner_message(
        &thread,
        "tools-bound",
        None,
        "Bind the plugin table",
        byok_remote::now_unix_ms(),
    )
    .await
    .unwrap();
    let end = tokio::time::Instant::now() + Duration::from_secs(35);
    let mut approved = false;
    loop {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let s = host.snapshot().await.unwrap();
        if let Some(c) = s.pending_approvals.iter().find(|c| c.thread_id == thread) {
            host.decide_thread_approval(&thread, &c.approval_id, true, "Approve once")
                .await
                .unwrap();
        }
        if !approved
            && let Some(card) = s
                .board
                .cards
                .iter()
                .find(|c| c.about.thread.as_str() == thread)
        {
            host.board_action(Act::Decide {
                card: card.id.clone(),
                shown: card.digest.clone(),
                approve: true,
            })
            .await
            .unwrap();
            approved = true;
        }
        if let Some(doc) = s.board.reports.items.iter().find(|r| r.thread == thread) {
            assert!(approved);
            assert_eq!(doc.draft.title, "Plugin totals");
            assert!(doc.draft.render().contains("365"));
            assert_eq!(mock.requests.lock().unwrap().len(), 5);
            let captured = doc.id.clone();
            host.board_action(action(Change::Refresh {
                id: doc.id.clone(),
                base: 1,
                element: "t".into(),
            }))
            .await
            .unwrap();
            let s = host.snapshot().await.unwrap();
            let fresh = s
                .board
                .reports
                .items
                .iter()
                .find(|r| r.id == captured)
                .unwrap();
            assert_eq!(fresh.rev, 2);
            assert!(fresh.draft.render().contains("438"));
            assert!(!fresh.draft.render().contains("999"));
            break;
        }
        let t = s.threads.iter().find(|t| t.id == thread).unwrap();
        if tokio::time::Instant::now() > end || t.status_slug == "blocked" {
            let log = model.requests.lock().unwrap();
            let tools = log.last().map(|r| {
                r["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|m| m["role"] == "tool")
                    .map(|m| m["content"].clone())
                    .collect::<Vec<_>>()
            });
            panic!(
                "plugin capture failed, status {}, calls {}, tools {:?}",
                t.subtitle,
                log.len(),
                tools
            );
        }
    }
    host.revoke_mcp_tool(&url, "totals").unwrap();
    assert!(host.board_action(refresh(4)).await.is_err());
    host.remove_plugin("local-tables").unwrap();
    assert!(host.board_action(refresh(4)).await.is_err());
    assert_eq!(
        host.snapshot()
            .await
            .unwrap()
            .board
            .reports
            .items
            .iter()
            .find(|d| d.id == id)
            .unwrap()
            .rev,
        4
    );
    let calls = mock.requests.lock().unwrap().clone();
    assert_eq!(calls.len(), 6);
    for call in calls {
        assert_eq!(call["name"], "totals");
        assert_eq!(call["arguments"], json!(request.input));
    }
    host.shutdown().await;
}

fn replied(snap: &boki_app::bridge::HostUiSnapshot, to: usize) -> Option<String> {
    let mut replies = snap.messages.iter();
    let mut replies = replies.by_ref().filter(|m| m.author_kind == "assistant");
    replies.nth(to).map(|m| m.text.clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn installed_agents_answer_without_a_model_and_one_for_tasks_waits_for_its_switch() {
    use boki_app::board::{BoardAction::Manage, Control};
    use boki_app::store::AgentState;
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical root");
    let open = || {
        let tenant = TenantId::new("tenant-agents").expect("tenant");
        open_real_host(
            PersonalHostConfig::new(&root, "boki-desktop", tenant).with_runtime_source(
                RuntimeSource::Candidates(vec![
                    common::installed_agent("opencode", true, true),
                    common::installed_agent("codex", false, false),
                    common::installed_agent("claude", true, false),
                    common::task_agent("grok"),
                    common::task_agent("cursor"),
                ]),
            ),
        )
    };
    let model = |id: &str| {
        Manage(Control::Model {
            bot: "boki".into(),
            provider: Some(id.into()),
        })
    };
    let host = open();
    host.bootstrap_host().await.expect("bootstrap");
    // It may arrive before Boki knows what is installed.
    host.submit_owner_message("thread-main", "rk-agent-1", None, "[[who]]", 1)
        .await
        .expect("submit");
    let reply = until(&host, 20, |snap| replied(snap, 0)).await;
    assert_eq!(reply, "claude sees claude grok");

    let agents = host.snapshot().await.unwrap().agents;
    let states: Vec<_> = agents
        .iter()
        .map(|a| (a.id.as_str(), a.state, a.allowed))
        .collect();
    assert_eq!(
        states,
        [
            ("opencode", AgentState::Ready, false),
            ("codex", AgentState::SignedOut, false),
            ("claude", AgentState::Ready, false),
            ("grok", AgentState::Ready, false),
        ]
    );
    host.board_action(model("agent:claude")).await.unwrap();
    host.board_action(model("agent:grok")).await.unwrap();
    assert!(host.board_action(model("agent:codex")).await.is_err());
    assert!(host.allow_agent("claude", true).is_err());
    assert!(host.allow_agent("grok", true).is_err());
    assert!(host.board_action(model("agent:cursor")).await.is_err());
    assert!(!agents.iter().find(|a| a.id == "grok").unwrap().subscribed);
    assert!(host.board_action(model("agent:opencode")).await.is_err());
    host.allow_agent("opencode", true).unwrap();
    host.board_action(model("agent:opencode")).await.unwrap();
    host.submit_owner_message("thread-main", "rk-agent-2", None, "[[who]]", 2)
        .await
        .expect("submit");
    let reply = until(&host, 20, |snap| replied(snap, 1)).await;
    assert_eq!(reply, "opencode sees claude grok opencode");
    host.allow_agent("opencode", false).unwrap();
    assert!(host.board_action(model("agent:opencode")).await.is_err());
    host.board_action(model("agent:claude")).await.unwrap();
    host.submit_owner_message("thread-main", "rk-agent-3", None, "[[who]]", 3)
        .await
        .expect("submit");
    let reply = until(&host, 20, |snap| replied(snap, 2)).await;
    assert_eq!(reply, "claude sees claude grok");
    host.allow_agent("opencode", true).unwrap();
    host.board_action(model("agent:opencode")).await.unwrap();
    // Usage can require a fresh login even when the CLI still reports a subscription.
    let quota = host.probe_account_quota("claude", None).await.unwrap();
    assert!(quota.verification_required);
    let state = host.snapshot().await.unwrap();
    let account = state
        .accounts
        .iter()
        .find(|a| a.is_default && a.runtime == "claude")
        .unwrap();
    assert!(account.verification_required && !account.active);
    host.shutdown().await;
    drop(host);

    let host = open();
    host.bootstrap_host().await.expect("bootstrap again");
    let kept = until(&host, 20, |snap| {
        let allowed = snap.agents.iter().filter(|a| a.allowed);
        let ids: Vec<_> = allowed.map(|a| a.id.clone()).collect();
        (!snap.agents.is_empty()).then_some(ids)
    });
    assert_eq!(kept.await, ["opencode"]);
    host.board_action(model("agent:opencode")).await.unwrap();
    host.board_action(model("agent:grok")).await.unwrap();
    host.allow_agent("opencode", false).unwrap();
    assert!(host.board_action(model("agent:opencode")).await.is_err());
    host.shutdown().await;
    drop(host);

    let kept = root.join("device/unattended-agents.json");
    assert!(kept.is_file());
    std::fs::write(&kept, "{").unwrap();
    let host = open();
    host.bootstrap_host()
        .await
        .expect("bootstrap with a broken file");
    let kept = until(&host, 20, |snap| {
        let found = snap.agents.iter().find(|a| a.id == "opencode");
        found.map(|a| a.allowed)
    });
    assert!(!kept.await);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_answers_and_takes_tasks_with_the_model_that_the_owner_chose() {
    use boki_app::board::{BoardAction::Manage, Control, Effort};
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical root");
    let tenant = TenantId::new("tenant-agent-models").expect("tenant");
    let host = open_real_host(
        PersonalHostConfig::new(&root, "boki-desktop", tenant).with_runtime_source(
            RuntimeSource::Candidates(vec![
                common::installed_agent("claude", true, false),
                // It cannot tell whether its login is a subscription.
                common::task_agent("grok"),
            ]),
        ),
    );
    host.bootstrap_host().await.expect("bootstrap");
    let models = until(&host, 20, |snap| {
        let has_listed = snap.agents.iter().filter(|a| !a.models.is_empty()).count() == 2;
        has_listed.then(|| snap.agents[0].models.clone())
    });
    let models = models.await;
    let models: Vec<_> = models.iter().map(|m| (&*m.id, &*m.name)).collect();
    let expected = [("large", "Large"), ("vendor/small:1", "vendor/small:1")];
    assert_eq!(models, expected);

    let model = |choice: &str| {
        Manage(Control::Model {
            bot: "boki".into(),
            provider: Some(choice.into()),
        })
    };
    for (turn, (choice, answer)) in [
        ("agent:claude", "claude on its own model"),
        ("agent:claude:vendor/small:1", "claude on vendor/small:1"),
        ("agent:grok:large", "grok on large"),
    ]
    .into_iter()
    .enumerate()
    {
        host.board_action(model(choice)).await.unwrap();
        let key = format!("rk-model-{turn}");
        host.submit_owner_message("thread-main", &key, None, "[[model]]", 1)
            .await
            .expect("submit");
        let reply = until(&host, 20, |snap| replied(snap, turn)).await;
        assert_eq!(reply, answer);
    }
    let gone = host.board_action(model("agent:claude:gone")).await;
    assert!(gone.is_err());

    let effort = |provider: &str, level: &str| {
        Manage(Control::Effort {
            bot: "boki".into(),
            choice: Some(Effort {
                provider: provider.into(),
                level: level.into(),
            }),
        })
    };
    let large = "agent:claude:large";
    host.board_action(model(large)).await.unwrap();
    // The model has no such level, and the bot uses no such model.
    for refused in [effort(large, "high"), effort("agent:claude", "ultra")] {
        assert!(host.board_action(refused).await.is_err());
    }
    host.board_action(effort(large, "ultra")).await.unwrap();
    for (turn, (choice, answer)) in [
        (large, "claude thinks: ultra"),
        // It was chosen for another model.
        ("agent:claude:vendor/small:1", "claude thinks: its own"),
        (large, "claude thinks: ultra"),
    ]
    .into_iter()
    .enumerate()
    {
        host.board_action(model(choice)).await.unwrap();
        let key = format!("rk-effort-{turn}");
        host.submit_owner_message("thread-main", &key, None, "[[effort]]", 1)
            .await
            .expect("submit");
        let reply = until(&host, 20, |snap| replied(snap, turn + 3)).await;
        assert_eq!(reply, answer);
    }
    // A bot whose owner has chosen no model thinks as chosen for the one that answers.
    let own = Manage(Control::Model {
        bot: "boki".into(),
        provider: None,
    });
    host.board_action(own).await.unwrap();
    host.board_action(effort("agent:claude", "low"))
        .await
        .unwrap();
    host.submit_owner_message("thread-main", "rk-effort-own", None, "[[effort]]", 1)
        .await
        .expect("submit");
    let reply = until(&host, 20, |snap| replied(snap, 6)).await;
    assert_eq!(reply, "claude thinks: low");

    let chosen = "agent:claude:large";
    host.board_action(Manage(Control::TaskModel {
        bot: "boki".into(),
        provider: Some(chosen.into()),
    }))
    .await
    .unwrap();
    host.submit_owner_message("thread-main", "rk-model-task", None, "[[delegate]]", 1)
        .await
        .expect("submit");
    until(&host, 20, |snap| {
        let mut threads = snap.board.thread_info.values();
        let task = threads.any(|thread| thread.model.as_deref() == Some(chosen));
        task.then_some(())
    })
    .await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_installed_agent_changes_nothing_for_an_owner_with_a_model() {
    use boki_app::board::{BoardAction::Manage, Control};
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical root");
    let open = |has_claude: bool| {
        let mut candidates = vec![common::keyed_candidate("pi")];
        candidates.extend(has_claude.then(|| common::installed_agent("claude", true, false)));
        let tenant = TenantId::new("tenant-keyed").expect("tenant");
        open_real_host(
            PersonalHostConfig::new(&root, "boki-desktop", tenant)
                .with_runtime_source(RuntimeSource::Candidates(candidates)),
        )
    };
    let host = open(true);
    host.save_provider("mine", "openai-chat", "https://llm.example", "m", "key")
        .expect("save");
    host.bootstrap_host().await.expect("bootstrap");
    until(&host, 20, |snap| (!snap.agents.is_empty()).then_some(())).await;
    host.submit_owner_message("thread-main", "rk-keyed-1", None, "[[who]]", 1)
        .await
        .expect("submit");
    let reply = until(&host, 20, |snap| replied(snap, 0)).await;
    assert_eq!(reply, "pi sees ");

    let choose = Manage(Control::Model {
        bot: "boki".into(),
        provider: Some("agent:claude".into()),
    });
    host.board_action(choose).await.unwrap();
    host.submit_owner_message("thread-main", "rk-keyed-2", None, "[[who]]", 2)
        .await
        .expect("submit");
    let reply = until(&host, 20, |snap| replied(snap, 1)).await;
    assert_eq!(reply, "claude sees claude");
    host.shutdown().await;
    drop(host);

    // The model does not stand in for an agent that is gone.
    let host = open(false);
    host.bootstrap_host().await.expect("bootstrap again");
    host.submit_owner_message("thread-main", "rk-keyed-3", None, "[[who]]", 3)
        .await
        .expect("submit");
    until(&host, 20, |snap| {
        let mut threads = snap.threads.iter();
        let is_gone = threads.any(|t| t.subtitle.contains("isn’t on this computer any more"));
        is_gone.then_some(())
    })
    .await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_outside_of_boki_counts_with_the_next_message() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical root");
    let signed_in = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let agent = common::agent_with_sign_in("codex", signed_in.clone(), false);
    let tenant = TenantId::new("tenant-sign-in").expect("tenant");
    let host = open_real_host(
        PersonalHostConfig::new(&root, "boki-desktop", tenant)
            .with_runtime_source(RuntimeSource::Candidates(vec![agent])),
    );
    host.bootstrap_host().await.expect("bootstrap");
    host.submit_owner_message("thread-main", "rk-in-1", None, "hi", 1)
        .await
        .expect("submit");
    let blocked = |snap: &boki_app::bridge::HostUiSnapshot| {
        let mut threads = snap.threads.iter();
        let blocked = threads.any(|t| t.subtitle.contains("or add a model first"));
        blocked.then_some(())
    };
    until(&host, 20, blocked).await;
    signed_in.store(true, std::sync::atomic::Ordering::SeqCst);
    host.submit_owner_message("thread-main", "rk-in-2", None, "again", 2)
        .await
        .expect("submit");
    until(&host, 20, |snap| replied(snap, 0)).await;
    host.shutdown().await;
}

/// Somebody signs in outside of Boki and looks at the usage. The turn that waits for the sign-in
/// goes on with an explicit look for agents, or with the next message.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_usage_check_starts_no_waiting_turn() {
    use byok_device::providers::{Capabilities, KeyChange, ProviderKey};
    // In the first case another model could run the turn already, so any retry shows.
    for (has_model, with_a_message) in [(true, false), (false, false), (false, true)] {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonical root");
        let signed_in = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let agents = vec![
            common::agent_with_sign_in("codex", signed_in.clone(), false),
            common::keyed_candidate("pi"),
        ];
        let tenant = TenantId::new("tenant-usage").expect("tenant");
        let host = open_real_host(
            PersonalHostConfig::new(&root, "boki-desktop", tenant)
                .with_runtime_source(RuntimeSource::Candidates(agents)),
        );
        host.save_provider("mine", "openai-chat", "https://llm.example", "m", "key")
            .unwrap();
        let mut models = host.providers().list().unwrap().into_iter().flatten();
        let model = models.next().unwrap();
        host.remove_provider("mine").unwrap();
        host.bootstrap_host().await.expect("bootstrap");
        host.submit_owner_message("thread-main", "rk-usage-1", None, "hi", 1)
            .await
            .expect("submit");
        let waits = |snap: &boki_app::bridge::HostUiSnapshot| {
            let mut threads = snap.threads.iter();
            threads.any(|t| t.subtitle.contains("or add a model first"))
        };
        let blocked = |snap: &_| waits(snap) && !snap.looking_for_agents;
        until(&host, 20, |snap| blocked(snap).then_some(())).await;
        // The look at the start tries the turn again when it ends.
        tokio::time::sleep(Duration::from_secs(2)).await;
        signed_in.store(true, std::sync::atomic::Ordering::SeqCst);
        if has_model {
            // Without a word to the turns.
            let none = Capabilities::new(Vec::new()).unwrap();
            let key = KeyChange::Set(ProviderKey::new("key".to_owned()));
            let (id, provider) = (&model.binding.profile_ref, model.provider.clone());
            host.providers().put(id, provider, &none, key).unwrap();
        }

        let told = host.probe_account_quota("codex", None).await.unwrap();
        assert!(matches!(
            told.quota.sign_in,
            boki_app::quota::SignIn::In { .. }
        ));
        // Longer than the pump of the turns sleeps.
        tokio::time::sleep(Duration::from_secs(6)).await;
        let snap = host.snapshot().await.unwrap();
        assert!(waits(&snap) && replied(&snap, 0).is_none());

        if with_a_message {
            host.submit_owner_message("thread-main", "rk-usage-2", None, "again", 2)
                .await
                .expect("submit");
            until(&host, 20, |snap| replied(snap, 1)).await;
        } else {
            host.look_for_agents().unwrap();
            until(&host, 20, |snap| replied(snap, 0)).await;
        }
        host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_a_worker_nobody_waits_for_agents() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical root");
    let tenant = TenantId::new("tenant-no-worker").expect("tenant");
    let host = open_real_host(
        PersonalHostConfig::new(&root, "boki-desktop", tenant)
            .with_runtime_source(RuntimeSource::Disabled),
    );
    host.bootstrap_host().await.expect("bootstrap");
    assert!(!host.snapshot().await.unwrap().looking_for_agents);
    host.shutdown().await;
}

/// It uses the sign-in of whoever runs it: `BOKI_TEST_AGENT=claude`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "talks to a real agent that is installed and signed in"]
async fn a_real_installed_agent_answers_in_the_main_chat() {
    use boki_app::board::{BoardAction::Manage, Control};
    let id = std::env::var("BOKI_TEST_AGENT").expect("BOKI_TEST_AGENT");
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical root");
    let tenant = TenantId::new("tenant-real-agent").expect("tenant");
    let host = open_real_host(
        PersonalHostConfig::new(&root, "boki-desktop", tenant)
            .with_runtime_source(RuntimeSource::WorkerBinary(find_boki_worker_binary())),
    );
    host.bootstrap_host().await.expect("bootstrap");
    let agents = until(&host, 60, |s| {
        (!s.looking_for_agents).then(|| s.agents.clone())
    });
    eprintln!("{:#?}", agents.await);
    let _ = host.allow_agent(&id, true);
    host.board_action(Manage(Control::Model {
        bot: "boki".into(),
        provider: Some(format!("agent:{id}")),
    }))
    .await
    .expect("choose the agent");
    let ask = "Reply with exactly the word pong and nothing else.";
    host.submit_owner_message("thread-main", "rk-real-1", None, ask, 1)
        .await
        .expect("submit");
    let reply = until(&host, 120, |snap| replied(snap, 0)).await;
    assert!(reply.to_lowercase().contains("pong"), "{reply}");
    host.shutdown().await;
}

/// The runtime owns the catalog: what it calls a service has to come back to it with the model.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_model_is_added_from_the_catalog_of_the_runtime() {
    use axum::http::{HeaderMap, StatusCode};
    use boki_app::store::{ProviderAccess, ProviderKeyState};

    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let host = open_real_host(real_host_config(&root).await);
    host.bootstrap_host().await.unwrap();

    let presets = host.provider_presets().await.expect("catalog");
    let find = |vendor: &str, plan: Option<&str>| {
        let mut presets = presets.iter();
        let found = presets.find(|p| p.vendor == vendor && p.plan.as_deref() == plan);
        found.unwrap_or_else(|| panic!("{vendor} {plan:?}")).clone()
    };
    let coding = find("zai", Some("coding"));
    let local = find("vllm", None);
    assert_eq!(coding.access, ProviderAccess::Api);
    assert_eq!(local.access, ProviderAccess::Local);

    // Under the names of the catalog a model answers, with a plan and without.
    let mock = MockOpenAiServer::start("bbs-local");
    for (at, vendor, plan) in [(0, "vllm", None), (1, "zai", Some("coding"))] {
        let served = ProviderDraft {
            name: "served".into(),
            vendor: Some(vendor.into()),
            plan: plan.map(str::to_owned),
            protocol: "openai-chat".into(),
            base_url: format!("http://127.0.0.1:{}/v1", mock.port),
            model: "gpt-4.1-mini".into(),
            ..ProviderDraft::default()
        };
        host.save_provider_draft(&served, "bbs-local").unwrap();
        let (key, now) = (format!("rk-{vendor}"), byok_remote::now_unix_ms());
        host.submit_owner_message("thread-main", &key, None, "hi", now)
            .await
            .unwrap();
        let reply = until(&host, 50, |snap| {
            let mut notes = snap.messages.iter().map(|m| m.delivery_note.as_deref());
            assert!(
                !notes.any(|n| n == Some("Failed")),
                "{vendor}: {:?}",
                snap.messages
            );
            replied(snap, at)
        });
        assert!(!reply.await.is_empty(), "{vendor}");
    }
    assert!(mock.requests.lock().unwrap().len() >= 2);
    assert!(mock.auth_errors.lock().unwrap().is_empty());
    host.remove_provider("served").unwrap();

    let route = &coding.routes[0];
    let paid = ProviderDraft {
        name: "zai-coding".into(),
        vendor: Some("zai".into()),
        plan: Some("coding".into()),
        protocol: route.protocol.into(),
        base_url: route.base_url.to_string(),
        model: "glm-test".into(),
        ..ProviderDraft::default()
    };
    host.save_provider_draft(&paid, "sk-plan").unwrap();
    // The key was given for the plan, not for the pay-as-you-go service.
    let other = ProviderDraft {
        plan: None,
        ..paid.clone()
    };
    host.save_provider_draft(
        &ProviderDraft {
            name: "copy".into(),
            ..paid.clone()
        },
        "sk-plan",
    )
    .unwrap();
    host.save_provider_draft(
        &ProviderDraft {
            name: "copy".into(),
            ..other
        },
        "",
    )
    .unwrap();

    let answer = |headers: HeaderMap| async move {
        if headers
            .get("authorization")
            .is_some_and(|v| v == "Bearer sk-list")
        {
            Ok(
                json!({"object": "list", "data": [{"id": "served-model", "object": "model"}]})
                    .to_string(),
            )
        } else {
            Err(StatusCode::UNAUTHORIZED)
        }
    };
    let app = axum::Router::new().route("/v1/models", axum::routing::get(answer));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let served = tokio::spawn(async move { axum::serve(listener, app).await });
    let own = ProviderDraft {
        name: "own-server".into(),
        vendor: Some("vllm".into()),
        protocol: "openai-chat".into(),
        base_url,
        model: "served-model".into(),
        key_optional: true,
        ..ProviderDraft::default()
    };
    let models = host.provider_models(&own, "sk-list").await.expect("models");
    let ids: Vec<_> = models.iter().map(|m| m.id.as_ref()).collect();
    assert_eq!(ids, ["served-model"]);
    let refused = host.provider_models(&own, "sk-wrong").await.unwrap_err();
    assert!(!refused.to_string().contains("sk-wrong"), "{refused}");
    served.abort();
    host.save_provider_draft(&own, "").unwrap();
    host.shutdown().await;
    drop(host);

    let host = open_real_host(real_host_config(&root).await);
    let saved: Vec<_> = host
        .providers()
        .list()
        .unwrap()
        .into_iter()
        .flatten()
        .collect();
    let service = |name: &str| {
        let mut saved = saved.iter();
        let found = saved
            .find(|p| p.binding.profile_ref.as_str() == name)
            .unwrap();
        (
            found.provider.vendor.as_deref(),
            found.provider.plan.as_deref(),
        )
    };
    assert_eq!(service("zai-coding"), (Some("zai"), Some("coding")));
    assert_eq!(service("own-server"), (Some("vllm"), None));
    let snapshot = host.snapshot().await.unwrap();
    let key = |name: &str| {
        let mut rows = snapshot.providers.iter();
        rows.find(|p| p.name == name).unwrap().key_state
    };
    assert_eq!(key("zai-coding"), ProviderKeyState::Stored);
    assert_eq!(key("copy"), ProviderKeyState::Missing);
    assert_eq!(key("own-server"), ProviderKeyState::NotNeeded);
    host.shutdown().await;
}

async fn attach_tables(host: &PersonalHostBridge, root: &std::path::Path) -> MockOpenAiServer {
    use boki_app::board::{BoardAction as Act, Control};
    use byok_device::plugins::{MCP_SCHEMA_1_1_0, PLUGIN_SCHEMA_1_1_0};
    let mock = MockOpenAiServer::start("local-plugin");
    let url = format!("http://127.0.0.1:{}/report-plugin", mock.port);
    let dir = root.join("table-plugin");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("plugin.json"), json!({"$schema": PLUGIN_SCHEMA_1_1_0, "name": "local-tables", "version": "1.0.0", "description": "Local table source"}).to_string()).unwrap();
    std::fs::write(dir.join("mcp.json"), json!({"$schema": MCP_SCHEMA_1_1_0, "mcpServers": {"tables": {"type": "streamable-http", "url": url}}}).to_string()).unwrap();
    assert!(host.install_plugin(&dir).unwrap().is_empty());
    host.board_action(Act::Manage(Control::Tool {
        bot: "boki".into(),
        id: "tables".into(),
        url: url.clone(),
        attach: true,
    }))
    .await
    .unwrap();
    host.allow_mcp_tool(&url, "totals").unwrap();
    mock
}

#[cfg(unix)]
const TASK_DRIVERS: [&str; 6] = ["dsh", "hermes", "omp", "grok", "opencode", "agy"];

#[cfg(unix)]
async fn local_drivers(root: &std::path::Path) -> Vec<byok_device::brains::Candidate> {
    use byok_brain::Brain;
    use byok_device::{brains::Candidate, worker::Workers};
    use std::os::unix::fs::PermissionsExt;

    let records = root.join("records");
    std::fs::create_dir(&records).unwrap();
    let workers = Workers::open(find_boki_worker_binary(), &records).unwrap();
    let env = byok_device::environment::of_agents(std::env::vars_os());
    let mut candidates = Vec::new();
    let ids = TASK_DRIVERS;
    for runtime in workers.brains(env).await.unwrap() {
        let id = runtime.descriptor().id.as_str();
        if ids.contains(&id) {
            let executable = root.join(id);
            std::fs::write(&executable, include_bytes!("fixtures/task-acp.py")).unwrap();
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
            candidates.push(Candidate {
                brain: Arc::new(runtime),
                executable: Some(executable),
            });
        }
    }
    assert_eq!(candidates.len(), ids.len());
    candidates
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grok_build_requires_verified_login_on_discovery_and_rescan() {
    use boki_app::board::{BoardAction::Manage, Control};
    use boki_app::store::AgentState;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let status = root.join("grok.status");
    std::fs::write(
        &status,
        "You are not authenticated.\nDefault model: grok-4.6",
    )
    .unwrap();
    let mut runtimes = local_drivers(&root).await;
    runtimes.retain(|candidate| candidate.brain.descriptor().id.as_str() == "grok");
    let host = open_real_host(
        PersonalHostConfig::new(
            &root,
            "boki-desktop",
            TenantId::new("tenant-grok-login").unwrap(),
        )
        .with_runtime_source(RuntimeSource::Candidates(runtimes)),
    );
    host.bootstrap_host().await.unwrap();
    for (response, state) in [
        (None, AgentState::SignedOut),
        (Some("You are logged in with grok.com."), AgentState::Ready),
        (Some("Default model: grok-4.7"), AgentState::Unknown),
    ] {
        if let Some(value) = response {
            std::fs::write(&status, value).unwrap();
            host.look_for_agents().unwrap();
        }
        let agent = until(&host, 30, |s| {
            s.agents
                .iter()
                .find(|a| a.id == "grok" && a.state == state)
                .cloned()
        })
        .await;
        assert!(!agent.subscribed && !agent.works_unchosen());
        for selection in [
            Control::Model {
                bot: "boki".into(),
                provider: Some("agent:grok".into()),
            },
            Control::TaskModel {
                bot: "boki".into(),
                provider: Some("agent:grok".into()),
            },
        ] {
            assert_eq!(
                host.board_action(Manage(selection)).await.is_ok(),
                state == AgentState::Ready
            );
        }
    }
    host.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_main_agents_call_tools_and_delegate_to_a_different_driver() {
    use boki_app::board::{BoardAction::Manage, Control};
    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let host = open_real_host(
        PersonalHostConfig::new(
            &root,
            "boki-desktop",
            TenantId::new("tenant-main-acp").unwrap(),
        )
        .with_runtime_source(RuntimeSource::Candidates(local_drivers(&root).await)),
    );
    host.bootstrap_host().await.unwrap();
    let mock = attach_tables(&host, &root).await;
    until(&host, 30, |s| (!s.looking_for_agents).then_some(())).await;
    for (index, id) in TASK_DRIVERS.iter().copied().enumerate() {
        let child = TASK_DRIVERS[(index + 1) % TASK_DRIVERS.len()];
        eprintln!("Main {id} delegates to {child}");
        mock.requests.lock().unwrap().clear();
        if id == "grok" {
            assert!(host.allow_agent(id, true).is_err());
        } else {
            host.allow_agent(id, true).unwrap();
        }
        if child != "grok" {
            host.allow_agent(child, true).unwrap();
        }
        let select = || {
            Manage(Control::Model {
                bot: "boki".into(),
                provider: Some(format!("agent:{id}")),
            })
        };
        host.board_action(select()).await.unwrap();
        host.board_action(Manage(Control::TaskModel {
            bot: "boki".into(),
            provider: Some(format!("agent:{child}")),
        }))
        .await
        .unwrap();
        host.submit_owner_message("thread-main", &format!("main-{id}"), None, "[[lead]]", 1)
            .await
            .unwrap();
        let ask = until(&host, 30, |s| s.pending_approvals.first().cloned()).await;
        assert_eq!(ask.thread_id, "thread-main");
        assert!(ask.target.contains("totals") && !ask.may_always_allow);
        assert!(mock.requests.lock().unwrap().is_empty());
        host.decide_thread_approval("thread-main", &ask.approval_id, true, "Approve once")
            .await
            .unwrap();
        let expected = format!("{id} received {child} checked 73 for {id}");
        until(&host, 45, |s| {
            s.messages
                .iter()
                .any(|m| {
                    m.thread_id == "thread-main"
                        && m.author_kind == "assistant"
                        && m.text == expected
                })
                .then_some(())
        })
        .await;
        assert_eq!(mock.requests.lock().unwrap().len(), 1);
        if id != "grok" {
            host.allow_agent(id, false).unwrap();
            assert!(host.board_action(select()).await.is_err());
        }
    }
    host.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bot_task_drivers_wait_for_approval_and_return_the_tool_result() {
    use boki_app::board::{BoardAction as Act, Control};
    let _guard = lock_tcp_port_test().await;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let ids = TASK_DRIVERS;
    let mut candidates = local_drivers(&root).await;
    candidates.push(common::installed_agent("claude", true, false));
    let host = open_real_host(
        PersonalHostConfig::new(&root, "boki-desktop", TenantId::new("tenant-acp").unwrap())
            .with_runtime_source(RuntimeSource::Candidates(candidates)),
    );
    host.bootstrap_host().await.unwrap();
    let mock = attach_tables(&host, &root).await;
    until(&host, 20, |s| (!s.looking_for_agents).then_some(())).await;
    for id in ids {
        // This report fixture scripts different replies by call count. Start each agent at the first.
        mock.requests.lock().unwrap().clear();
        eprintln!("Bot task via {id}");
        let provider = Some(format!("agent:{id}"));
        let select = || {
            Act::Manage(Control::TaskModel {
                bot: "boki".into(),
                provider: provider.clone(),
            })
        };
        if id == "grok" {
            assert!(host.allow_agent(id, true).is_err());
        } else {
            assert!(host.board_action(select()).await.is_err());
            host.allow_agent(id, true).unwrap();
        }
        host.board_action(select()).await.unwrap();
        host.submit_owner_message("thread-main", &format!("rk-{id}"), None, "[[delegate]]", 1)
            .await
            .unwrap();
        let asked = until(&host, 15, |s| s.pending_approvals.first().cloned()).await;
        let thread = asked.thread_id;
        assert_ne!(thread, "thread-main");
        assert!(asked.target.contains("totals"));
        assert!(!asked.may_always_allow);
        assert!(mock.requests.lock().unwrap().is_empty());
        host.decide_thread_approval(&thread, &asked.approval_id, true, "Approve once")
            .await
            .unwrap();
        let reply = until(&host, 15, |s| {
            s.messages
                .iter()
                .find(|m| m.thread_id == thread && m.author_kind == "assistant")
                .map(|m| m.text.clone())
        })
        .await;
        assert!(reply.starts_with(id) && reply.contains("73"), "{reply}");
        let marker = format!("{id} fixture-totals");
        until(&host, 20, |s| {
            s.messages
                .iter()
                .any(|m| {
                    m.thread_id == "thread-main"
                        && m.author_kind == "assistant"
                        && m.text.contains(&marker)
                        && m.text.contains("73")
                })
                .then_some(())
        })
        .await;
        assert_eq!(mock.requests.lock().unwrap().len(), 1);
        if id != "grok" {
            host.allow_agent(id, false).unwrap();
            assert!(host.board_action(select()).await.is_err());
        }
    }
    host.shutdown().await;
}

/// As above. The agent has no gate of its own, so Boki asks about the tool that it gives it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "talks to a real agent that is installed and signed in"]
async fn a_real_installed_agent_waits_for_the_owner_before_it_uses_a_connected_tool() {
    use boki_app::board::{BoardAction as Act, Control};
    let _guard = lock_tcp_port_test().await;
    let id = std::env::var("BOKI_TEST_AGENT").expect("BOKI_TEST_AGENT");
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical root");
    let tenant = TenantId::new("tenant-real-tool").expect("tenant");
    let host = open_real_host(
        PersonalHostConfig::new(&root, "boki-desktop", tenant)
            .with_runtime_source(RuntimeSource::WorkerBinary(find_boki_worker_binary())),
    );
    host.bootstrap_host().await.expect("bootstrap");
    let mock = attach_tables(&host, &root).await;
    until(&host, 60, |s| (!s.looking_for_agents).then_some(())).await;
    // An agent that cannot chat gets its task from one that can.
    let lead = std::env::var("BOKI_TEST_LEAD").ok();
    let _ = host.allow_agent(&id, true);
    let chats = lead.as_deref().unwrap_or(&id);
    host.board_action(Act::Manage(Control::Model {
        bot: "boki".into(),
        provider: Some(format!("agent:{chats}")),
    }))
    .await
    .expect("choose the agent");
    let ask = "Call the tool `totals` of the MCP server `tables` once, with {\"desk\":{}}. Then reply with only the amount from its answer.";
    let thread = if lead.is_some() {
        let ask = format!(
            "Open exactly one task with the provider `agent:{id}`, and do not use the tool yourself. Its request, word for word: {ask}"
        );
        host.submit_owner_message("thread-main", "rk-tool-1", None, &ask, 1)
            .await
            .expect("submit");
        None
    } else {
        let thread = host
            .board_action(Act::OpenThread {
                bot: "boki".into(),
                title: "Totals".into(),
                request: "real-tool".into(),
            })
            .await
            .unwrap();
        host.submit_owner_message(&thread, "rk-tool-1", None, ask, 1)
            .await
            .expect("submit");
        Some(thread)
    };
    let asked = until(&host, 180, |s| s.pending_approvals.first().cloned()).await;
    eprintln!("{asked:#?}");
    let thread = thread.unwrap_or_else(|| asked.thread_id.clone());
    assert_eq!(asked.thread_id, thread);
    assert!(asked.target.contains("totals"), "{}", asked.target);
    assert!(!asked.may_always_allow);
    assert!(mock.requests.lock().unwrap().is_empty());
    host.decide_thread_approval(&thread, &asked.approval_id, true, "Approve once")
        .await
        .unwrap();
    let reply = until(&host, 120, |s| {
        let mut of_task = s.messages.iter().filter(|m| m.thread_id == thread);
        let reply = of_task.find(|m| m.author_kind == "assistant");
        reply.map(|m| m.text.clone())
    });
    let reply = reply.await;
    assert!(reply.contains("73"), "{reply}");
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
    host.shutdown().await;
}

/// A real adapter child and durable Host, without signing into any external service.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Set BOKI_TEST_MESSENGER_DIR to the packaged messenger directory"]
async fn packaged_messenger_guides_local_delivery_reconnect_and_revoke() {
    use boki_app::bridge::SharedSecrets;
    use boki_app::messenger::{Command, Service};
    use byok_channels::chat::App;
    use byok_device::identity::Secrets;
    let folder = std::path::PathBuf::from(std::env::var_os("BOKI_TEST_MESSENGER_DIR").unwrap());
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let config = PersonalHostConfig::new(root, "boki-desktop", TenantId::new("trial").unwrap())
        .with_runtime_source(RuntimeSource::Candidates(vec![common::gated_candidate(
            "pi",
        )]))
        .with_fallback_selection(common::device_default_target("pi"));
    let (sign_key, host_keys) = generate_host_keys();
    use byok_platform::key_store::KeyStoreError;
    use std::sync::atomic::{AtomicU8, Ordering};
    #[derive(Default)]
    struct TrialVault {
        keys: MemorySecrets,
        lock: AtomicU8,
    }
    impl Secrets for TrialVault {
        fn read(&self, key: &str) -> Result<Option<Vec<u8>>, KeyStoreError> {
            if key == "boki.chat.trial.local" {
                match self.lock.load(Ordering::SeqCst) {
                    1 => return Err(KeyStoreError::NeedsUser),
                    2 => return Err(KeyStoreError::Unavailable("test")),
                    _ => {}
                }
            }
            self.keys.read(key)
        }
        fn write(&self, key: &str, bytes: &[u8]) -> Result<(), KeyStoreError> {
            self.keys.write(key, bytes)
        }
        fn delete(&self, key: &str) -> Result<(), KeyStoreError> {
            self.keys.delete(key)
        }
    }
    let trial = Arc::new(TrialVault::default());
    let vault = SharedSecrets::new(trial.clone());
    let bridge = Arc::new(
        PersonalHostBridge::open(config, host_keys, sign_key, Box::new(vault.clone())).unwrap(),
    );
    bridge.bootstrap_host().await.unwrap();
    let start = || Service::start(&bridge, vault.clone(), &folder);
    let mut service = start();
    macro_rules! wait {
        ($svc:ident,$app:expr,$condition:expr) => {{
            tokio::time::timeout(
                Duration::from_secs(20),
                $svc.state
                    .wait_for(|states| states.get($app.platform()).is_some_and($condition)),
            )
            .await
            .expect($app.platform())
            .unwrap();
        }};
    }
    for app in App::ALL.into_iter().filter(|app| app.supported()) {
        assert!(service.send(app, Command::Guide));
        wait!(service, app, |state| state.status == "guide"
            && state.guide["method"]["kind"].is_string());
        assert_eq!(service.state.borrow()[app.platform()].bot, "boki");
        if app != App::Local {
            assert!(service.send(app, Command::Cancel));
            wait!(service, app, |state| state.status.is_empty());
        }
    }
    assert!(service.send(App::Local, Command::Start(None)));
    wait!(service, App::Local, |state| state.owner.is_some());
    assert!(service.send(App::Local, Command::Post("Hello from Local".into())));
    wait!(service, App::Local, |state| state.answer.as_deref()
        == Some("Scripted reply."));
    for (id, name) in [("ada", "Ada"), ("chat-room-private", "Room only")] {
        bridge
            .board_action(boki_app::board::BoardAction::Bot {
                id: id.into(),
                name: name.into(),
                instructions: String::new(),
                edit: false,
            })
            .await
            .unwrap();
    }
    let initial = service.state.borrow()["local"].account.clone();
    assert!(service.send(App::Local, Command::Post("/switch".into())));
    wait!(service, App::Local, |s| s
        .answer
        .as_deref()
        .is_some_and(|a| a.contains("Ada") && a.contains("[Main]")));
    {
        let state = service.state.borrow();
        let menu = state["local"].answer.as_deref().unwrap();
        assert!(!menu.contains("Room only"));
        assert_eq!(state["local"].bot, "boki");
    }
    // An added Bot sorts ahead of Ada, but the numbers already delivered to the owner
    // must continue to name the same targets until the next menu.
    bridge
        .board_action(boki_app::board::BoardAction::Bot {
            id: "aaron".into(),
            name: "Aaron".into(),
            instructions: String::new(),
            edit: false,
        })
        .await
        .unwrap();
    for (choice, target, name) in [
        ("/switch 2", "ada", "Ada"),
        ("/switch 1", "boki", "Boki"),
        ("/switch 2", "ada", "Ada"),
    ] {
        assert!(service.send(App::Local, Command::Post(choice.into())));
        wait!(service, App::Local, |s| {
            s.bot == target
                && s.answer
                    .as_deref()
                    .is_some_and(|a| a.contains(name) && !a.contains("[Main]"))
        });
    }
    service.stop().await;
    let original = trial.keys.read("boki.chat.trial.local").unwrap();
    assert!(original.is_some());
    trial.lock.store(1, Ordering::SeqCst);
    let mut reopened = start();
    wait!(reopened, App::Local, |state| state.status
        == "key_store_locked");
    trial.lock.store(2, Ordering::SeqCst);
    assert!(reopened.send(App::Local, Command::Cancel));
    assert!(reopened.send(App::Local, Command::Retry));
    wait!(reopened, App::Local, |state| state.status == "key_store");
    assert!(trial.keys.read("boki.chat.trial.local").unwrap() == original);
    trial.lock.store(0, Ordering::SeqCst);
    assert!(reopened.send(App::Local, Command::Cancel));
    assert!(reopened.send(App::Local, Command::Retry));
    wait!(reopened, App::Local, |state| state.owner.is_some()
        && state.bot == "ada"
        && state.account == initial);
    assert!(trial.keys.read("boki.chat.trial.local").unwrap() == original);
    assert!(reopened.send(App::Local, Command::Post("After switch".into())));
    wait!(reopened, App::Local, |s| s.answer.as_deref()
        == Some("Scripted reply."));
    let messages = bridge.snapshot().await.unwrap().messages;
    assert!(
        messages
            .iter()
            .any(|m| m.thread_id == "main-ada" && m.text == "After switch")
    );
    assert!(messages.iter().all(|m| !m.text.starts_with("/switch")));
    assert!(reopened.send(App::Local, Command::Disconnect));
    wait!(reopened, App::Local, |state| state.status.is_empty());
    reopened.stop().await;
    assert!(vault.read("boki.chat.trial.local").unwrap().is_none());
    bridge.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Set BOKI_TEST_MESSENGER_DIR to the packaged messenger directory"]
async fn packaged_messenger_survives_a_host_kill_and_a_replayed_room_event() {
    use boki_app::bridge::{FileSecrets, SharedSecrets};
    use boki_app::messenger::{Command as ChatCommand, Service};
    use byok_channels::chat::App;
    use std::fs;
    const CHILD: &str = "BOKI_TEST_MESSENGER_CRASH";
    let child = std::env::var_os(CHILD).is_some();
    let tmp = TempDir::new().unwrap();
    let root = if child {
        std::env::current_dir().unwrap()
    } else {
        tmp.path().canonicalize().unwrap()
    };
    let folder = root.join("transport");
    let real = std::path::PathBuf::from(std::env::var_os("BOKI_TEST_MESSENGER_DIR").unwrap());
    if !child {
        fs::create_dir(&folder).unwrap();
        let node = format!("node{}", std::env::consts::EXE_SUFFIX);
        fs::copy(real.join(&node), folder.join(&node)).unwrap();
        // Simulate Telegram on the adapter boundary. Every reconnect replays the same provider IDs.
        fs::write(folder.join("main.mjs"),r#"
import {createInterface} from 'node:readline';
import {appendFileSync} from 'node:fs';
const emit=(kind,data)=>console.log(JSON.stringify({kind,data}));
const msg=(kind,id,user='owner')=>emit('message',{id,chat:{kind,platformId:kind+'-A'},forwarded:false,user,name:'A',text:id});
emit('guide',{method:{kind:'qr'}});
for await(const line of createInterface({input:process.stdin})){
 const {kind,data}=JSON.parse(line);
 if(kind==='start'){
    if(!data.saved)emit('save',{credentials:{},platform:'telegram',ownerId:'owner'});
    emit('ready',{bot:{id:'bot'},capabilities:{maxTextLength:1000}});
    emit('owner','owner');
    msg('dm','stranger','other');
    msg('dm','private-message');
    msg('group','room-message');
    emit('setup',{replayed:true});
 }else if(kind==='send'){
    appendFileSync(new URL('./out',import.meta.url),JSON.stringify(data)+'\n');
    emit('sent',data.replyTo==='uncertain'?{kind:'uncertain'}:{kind:'sent',platformId:data.replyTo+'-reply'});
 }else if(kind==='setup'){
    msg(data==='uncertain'?'dm':'group',data);
 }
}
"#).unwrap();
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "packaged_messenger_survives_a_host_kill_and_a_replayed_room_event",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .current_dir(&root)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while !root.join("ready").exists() {
            assert!(
                process.try_wait().unwrap().is_none(),
                "trial child exited early"
            );
            if tokio::time::Instant::now() > deadline {
                let _ = process.kill();
                let _ = process.wait();
                panic!("trial chat did not finish");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        process.kill().unwrap();
        process.wait().unwrap();
    }
    let config = PersonalHostConfig::new(
        root.clone(),
        "boki-desktop",
        TenantId::new("trial").unwrap(),
    )
    .with_runtime_source(RuntimeSource::Candidates(vec![common::gated_candidate(
        "pi",
    )]))
    .with_fallback_selection(common::device_default_target("pi"));
    let host = Arc::new(open_real_host(config));
    host.bootstrap_host().await.unwrap();
    let keys = SharedSecrets::new(Arc::new(FileSecrets::open(&root.join("grants")).unwrap()));
    let mut service = Service::start(&host, keys, &folder);
    macro_rules! send {
        ($cmd:expr) => {
            assert!(service.send(App::Telegram, $cmd))
        };
    }
    macro_rules! see {
        ($condition:expr) => {{
            let state = tokio::time::timeout(
                Duration::from_secs(15),
                service
                    .state
                    .wait_for(|s| s.get("telegram").is_some_and($condition)),
            )
            .await
            .unwrap()
            .unwrap();
            state["telegram"].clone()
        }};
    }
    if child {
        // QR onboarding starts from one Connect action, with no Bot selection.
        send!(ChatCommand::Connect);
        let denied = see!(|s| !s.pending.is_empty());
        let room = denied.pending.keys().next().unwrap().clone();
        assert!(denied.rooms.is_empty());
        assert!(
            host.snapshot()
                .await
                .unwrap()
                .messages
                .iter()
                .all(|m| m.text != "room-message" && m.text != "stranger")
        );
        send!(ChatCommand::Room(room, true));
        let _ = see!(|s| !s.rooms.is_empty());
        send!(ChatCommand::Setup(Some("room-message".into())));
        until(&host, 20, |snap| {
            let rooms = &snap.board.automation.deliveries;
            (rooms.len() == 2
                && rooms
                    .values()
                    .all(|rows| rows.first().is_some_and(|r| r.state == "Delivered")))
            .then_some(())
        })
        .await;
        fs::write(root.join("ready"), []).unwrap();
        std::io::stdin().read_line(&mut String::new()).unwrap();
        panic!("the trial parent disconnected");
    }
    let replay = see!(|s| s.last.is_some() && !s.rooms.is_empty() && s.setup["replayed"] == true);
    let address = replay.rooms.keys().next().unwrap().clone();
    send!(ChatCommand::Room(address, false));
    let _ = see!(|s| s.rooms.is_empty());
    send!(ChatCommand::Setup(Some("after-revoke".into())));
    let _ = see!(|s| !s.pending.is_empty());
    let snapshot = host.snapshot().await.unwrap();
    let inputs = |body: &str| {
        snapshot
            .messages
            .iter()
            .filter(|m| m.text == body)
            .map(|m| m.thread_id.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(inputs("private-message"), ["thread-main"]);
    let rooms = inputs("room-message");
    assert_eq!(rooms.len(), 1);
    assert_ne!(rooms[0], "thread-main");
    assert!(inputs("stranger").is_empty() && inputs("after-revoke").is_empty());
    let out = fs::read_to_string(folder.join("out")).unwrap();
    let replies: Vec<Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 2);
    assert!(
        replies
            .iter()
            .any(|r| r["replyTo"] == "room-message" && r["chat"]["platformId"] == "group-A")
    );
    assert!(
        replies
            .iter()
            .any(|r| r["replyTo"] == "private-message" && r["chat"]["platformId"] == "dm-A")
    );
    send!(ChatCommand::Setup(Some("uncertain".into())));
    until(&host, 20, |snap| {
        let rows = snap.board.automation.deliveries.get("boki")?;
        (rows.len() == 2 && rows.iter().any(|row| row.resend)).then_some(())
    })
    .await;
    let delivered = host
        .messaging()
        .deliveries(host.tenant_id(), &BotId::new("boki").unwrap(), 12)
        .await
        .unwrap();
    assert!(delivered.iter().any(|d| matches!(
        d.shown(byok_remote::now_unix_ms()),
        byok_bot_collaboration::messaging::Shown::Unknown
    )));
    send!(ChatCommand::Disconnect);
    let _ = see!(|s| s.status.is_empty());
    assert_eq!(
        fs::read_to_string(folder.join("out"))
            .unwrap()
            .lines()
            .count(),
        3
    );
    service.stop().await;
    host.shutdown().await;
}
