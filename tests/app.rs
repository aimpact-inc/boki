//! Headless integration and domain tests for Boki (`nsh_testing::Headless` + manual `Clock`).

use std::time::{Duration, SystemTime};

use boki_app::corgi::{
    CORGI_ASSETS, CORGI_FPS, CORGI_FRAME_MS, CorgiFrameState, CorgiInput, CorgiPlaybackMode,
    CorgiState, PlaybackKey, ReviewDedup, corgi_image_asset, corgi_indicator, resolve_corgi_state,
    select_display_frame,
};
use boki_app::store::{
    BokiState, BokiStore, DesktopTab, HostReceipt, MaintenanceLockState, MessageAuthor,
    MobileConnectionState, MobileScreen, PendingRequestStatus, RETRY_WATCHDOG_MS, ReceiptReply,
    RelayUiState, RequestKey, ThreadKind, ThreadStatus, TurnId,
};
use boki_app::ui::ensure_boki_theme;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_core::time::{Clock, now};
use nsh_engine::{ColorScheme, EngineConfig, Environment, Points, Root, Size};
use nsh_testing::Headless;

fn desktop_engine(color_scheme: ColorScheme, reduce_motion: bool) -> Headless {
    Headless::start(EngineConfig {
        viewport: Size::new(Points(1280.0), Points(820.0)),
        environment: Environment {
            os: Os::MacOs,
            color_scheme,
            reduce_motion,
            ..Environment::default()
        },
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<boki_app::App>())
    })
    .expect("start desktop headless")
}

fn mobile_engine(color_scheme: ColorScheme, reduce_motion: bool) -> Headless {
    Headless::start(EngineConfig {
        viewport: Size::new(Points(390.0), Points(844.0)),
        environment: Environment {
            os: Os::Ios,
            color_scheme,
            reduce_motion,
            ..Environment::default()
        },
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<boki_app::App>())
    })
    .expect("start mobile headless")
}

#[test]
fn corgi_manifest_rules_and_monotonic_20fps_frames() {
    assert_eq!(CORGI_FPS, 20);
    assert_eq!(CORGI_FRAME_MS, 50);

    // Idle loops over 80 frames (4.0s).
    assert_eq!(CorgiState::Idle.mode(), CorgiPlaybackMode::Loop);
    let idle_key = PlaybackKey {
        thread_id: "t-main".into(),
        state: CorgiState::Idle,
        review_seq: 0,
    };
    let f0 = CorgiFrameState::at_elapsed(idle_key.clone(), 0, false, false);
    assert_eq!(f0.frame, 0);
    assert_eq!(f0.asset_path, "brand/boki/product/idle/loop.webp");
    assert!(f0.timer_active);
    let f_wrap = CorgiFrameState::at_elapsed(idle_key.clone(), 4000 + 150, false, false);
    assert_eq!(f_wrap.frame, 3);

    // Working loops over 16 frames (0.8s) and skips expired frames monotonically.
    let working_key = PlaybackKey {
        thread_id: "t-main".into(),
        state: CorgiState::Working,
        review_seq: 0,
    };
    let w = CorgiFrameState::at_elapsed(working_key, 950, false, false);
    assert_eq!(w.frame, 3); // floor(950 / 50) = 19; 19 % 16 = 3
    assert_eq!(w.asset_path, "brand/boki/product/working/loop.webp");

    // `waiting` NEVER maps to `working`.
    let waiting = CorgiInput {
        thread_id: "t-wait".into(),
        kind: ThreadKind::Task,
        status: ThreadStatus::Waiting,
        needs_you_reason: None,
        review_seq: 0,
    };
    assert_eq!(resolve_corgi_state(&waiting), None);

    // `needs-you` is 22-frame once-hold (1.1s), holds static frame 021 and stops timer.
    let needs_key = PlaybackKey {
        thread_id: "t-main".into(),
        state: CorgiState::NeedsYou,
        review_seq: 0,
    };
    let n5 = CorgiFrameState::at_elapsed(needs_key.clone(), 275, false, false);
    assert_eq!(n5.frame, 5);
    assert_eq!(n5.asset_path, "brand/boki/product/needs-you/frames/005.png");
    assert!(n5.timer_active);
    let n_done = CorgiFrameState::at_elapsed(needs_key.clone(), 1100, false, false);
    assert_eq!(n_done.frame, 21);
    assert_eq!(n_done.asset_path, "brand/boki/product/needs-you/static.png");
    assert!(n_done.holding_static);
    assert!(!n_done.timer_active);

    // `ready-for-review` only triggers on non-main threads, deduped by (thread_id, review_seq).
    let main_review = CorgiInput {
        thread_id: "t-main".into(),
        kind: ThreadKind::Main,
        status: ThreadStatus::ReadyForReview,
        needs_you_reason: None,
        review_seq: 1,
    };
    assert_eq!(resolve_corgi_state(&main_review), None);

    let task_review = CorgiInput {
        thread_id: "t-task".into(),
        kind: ThreadKind::Task,
        status: ThreadStatus::ReadyForReview,
        needs_you_reason: None,
        review_seq: 7,
    };
    assert_eq!(
        resolve_corgi_state(&task_review),
        Some(CorgiState::ReadyForReview)
    );
    let mut dedup = ReviewDedup::default();
    assert!(dedup.should_play("t-task", 7, true));
    assert!(!dedup.should_play("t-task", 7, true));
    assert!(dedup.should_play("t-task", 8, true));

    let rev_key = PlaybackKey::from_input(&task_review, CorgiState::ReadyForReview);
    let r_done = CorgiFrameState::at_elapsed(rev_key.clone(), 1600, false, false);
    assert_eq!(r_done.frame, 31);
    assert_eq!(
        r_done.asset_path,
        "brand/boki/product/ready-for-review/static.png"
    );
    assert!(!r_done.timer_active);

    // Reduced Motion always returns static.png with timer stopped.
    let reduced = CorgiFrameState::at_elapsed(rev_key, 200, true, false);
    assert_eq!(reduced.frame, 31);
    assert_eq!(
        reduced.asset_path,
        "brand/boki/product/ready-for-review/static.png"
    );
    assert!(reduced.holding_static);
    assert!(!reduced.timer_active);

    // Offline / Failed / Blocked / Resolved return None.
    for status in [
        ThreadStatus::Offline,
        ThreadStatus::Failed,
        ThreadStatus::Blocked,
        ThreadStatus::Resolved,
    ] {
        assert_eq!(
            resolve_corgi_state(&CorgiInput {
                thread_id: "t".into(),
                kind: ThreadKind::Task,
                status,
                needs_you_reason: None,
                review_seq: 2,
            }),
            None
        );
    }
}

#[test]
fn three_identity_reply_turn_coalescing_and_receipt_watchdog() {
    let mut state = BokiState::default();
    let tid = "thread-main";

    // Two distinct owner messages produce distinct RequestKey + MessageKey.
    let (req1, msg1) = state
        .send_owner_message(tid, "First note", 1_000, false)
        .expect("send 1");
    let (req2, msg2) = state
        .send_owner_message(tid, "Second note", 2_000, false)
        .expect("send 2");
    assert_ne!(req1, req2);
    assert_ne!(msg1, msg2);

    // Before 15s watchdog threshold: no retry.
    assert!(
        state
            .tick_watchdog(1_000 + RETRY_WATCHDOG_MS - 1)
            .is_empty()
    );

    // At 15s threshold: watchdog retries ORIGINAL RequestKey without synthesizing settlement.
    let retried = state.tick_watchdog(1_000 + RETRY_WATCHDOG_MS);
    assert_eq!(retried, vec![req1.clone()]);
    assert!(matches!(
        state
            .pending_requests
            .iter()
            .find(|r| r.request_key == req1)
            .unwrap()
            .status,
        PendingRequestStatus::Retrying
    ));

    // Selecting threads or refreshing views does NOT settle either request.
    state.select_thread("thread-review-1");
    state.select_thread(tid);
    assert!(matches!(
        state
            .pending_requests
            .iter()
            .find(|r| r.request_key == req2)
            .unwrap()
            .status,
        PendingRequestStatus::InFlight
    ));

    // Both RequestKeys settle to the SAME TurnId (Reply::Turn coalescing).
    let shared_turn = TurnId::new("turn-coalesced-9");
    assert!(state.apply_receipt(HostReceipt {
        request_key: req1.clone(),
        reply: ReceiptReply::Turn(shared_turn.clone()),
    }));
    assert!(state.apply_receipt(HostReceipt {
        request_key: req2.clone(),
        reply: ReceiptReply::Turn(shared_turn.clone()),
    }));

    let m1 = state
        .messages
        .iter()
        .find(|m| m.key == msg1)
        .expect("m1 kept");
    let m2 = state
        .messages
        .iter()
        .find(|m| m.key == msg2)
        .expect("m2 kept");
    assert_eq!(m1.turn_id.as_ref(), Some(&shared_turn));
    assert_eq!(m2.turn_id.as_ref(), Some(&shared_turn));
    assert!(!m1.coalesced);
    assert!(m2.coalesced);
    assert_eq!(m1.author, MessageAuthor::Owner);
    assert_eq!(m2.author, MessageAuthor::Owner);

    // Unknown RequestKey is ignored.
    assert!(!state.apply_receipt(HostReceipt {
        request_key: RequestKey::new("req-unknown"),
        reply: ReceiptReply::Turn(shared_turn),
    }));
}

#[test]
fn desktop_workbench_light_dark_and_maintenance_lock() -> Result<(), String> {
    for scheme in [ColorScheme::Light, ColorScheme::Dark] {
        let mut app = desktop_engine(scheme, false);
        app.wait_for("id:desktop-shell")?;
        app.wait_for("id:boki-corgi-header")?;
        app.wait_for("Needs your decision")?;
        app.wait_for("text:Impact: Creates one calendar event for tomorrow at 09:00.")?;

        // Default-off loopback listener has 0 TCP ports.
        app.wait_for("Host · 0 TCP ports")?;

        // Toggle MaintenanceLock drain blocks mutating actions in chat.
        app.press("id:nav-tab-updates")?;
        app.wait_for("id:desktop-updates-panel")?;
        app.press("id:desktop-lock-drain")?;
        app.wait_for("text:Draining: Preparing native package handover")?;
        app.press("id:nav-tab-chat")?;
        app.wait_for("id:desktop-maintenance-banner")?;
        assert!(!app.screen().enabled("id:desktop-approve-once")?);

        // Unlocking re-enables ToolGate approval actions.
        app.press("id:nav-tab-updates")?;
        app.press("id:desktop-lock-unlock")?;
        app.press("id:nav-tab-chat")?;
        assert!(app.screen().enabled("id:desktop-approve-once")?);

        // Desktop-only RemoteApprover AlwaysAllow lives in MCP panel.
        app.press("id:nav-tab-mcp")?;
        app.wait_for("Desktop-only AlwaysAllow")?;

        // Opt-in Mobile Remote pairing opens loopback listener only when toggled ON.
        app.press("id:nav-tab-remote")?;
        app.wait_for("id:desktop-remote-panel")?;
        app.type_text(
            "id:desktop-remote-tunnel-input",
            "https://boki-desktop-test.example",
        )?;
        app.press("id:desktop-remote-enable-switch")?;
        app.wait_for("id:desktop-pairing-qr-card")?;
        app.wait_for("Host · 1 TCP ports")?;
        app.wait_for("QR Pairing Ready")?;
        assert!(
            app.screen()
                .texts()
                .iter()
                .any(|t| t.starts_with("byok-remote://v1/pair?"))
        );
    }
    Ok(())
}

#[test]
fn mobile_shell_reconciliation_and_no_admin_controls() -> Result<(), String> {
    use boki_app::bridge::{MemorySecrets, PersonalHostBridge, PersonalHostConfig};
    use boki_remote::{HostKeys, P256PrivateKey};
    use byok_kernel::{RunId, TenantId};

    let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    let tmp = tempfile::TempDir::new().map_err(|e| e.to_string())?;
    let root = tmp.path().canonicalize().map_err(|e| e.to_string())?;
    let mut sign_bytes = [0u8; 32];
    let mut kem_bytes = [0u8; 32];
    getrandom::fill(&mut sign_bytes).map_err(|e| e.to_string())?;
    getrandom::fill(&mut kem_bytes).map_err(|e| e.to_string())?;
    let sign = P256PrivateKey::from_bytes(&sign_bytes).map_err(|e| e.to_string())?;
    let kem = P256PrivateKey::from_bytes(&kem_bytes).map_err(|e| e.to_string())?;
    let host_keys =
        std::sync::Arc::new(HostKeys::new(sign.clone(), kem).map_err(|e| e.to_string())?);
    let tenant = TenantId::new("tenant-boki-mobile-ui").map_err(|e| e.to_string())?;
    let bridge = std::sync::Arc::new(
        PersonalHostBridge::open(
            PersonalHostConfig::new(root, "boki-desktop", tenant),
            host_keys,
            sign,
            Box::new(MemorySecrets::default()),
        )
        .map_err(|e| e.to_string())?,
    );
    let (addr, pairing) = rt.block_on(async {
        bridge
            .bootstrap_default_workspace()
            .await
            .map_err(|e| e.to_string())?;
        let addr = bridge.enable_remote().await.map_err(|e| e.to_string())?;
        let pairing = bridge
            .start_pairing("https://my-boki.example")
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((addr, pairing))
    })?;

    let mut app = mobile_engine(ColorScheme::Light, true);
    app.wait_for("id:mobile-shell")?;
    app.wait_for("id:mobile-pairing-screen")?;

    // Strictly zero AlwaysAllow / MCP / provider / account / update admin UI on mobile.
    assert!(!app.screen().shows("Always allow (Desktop)"));
    assert!(!app.screen().shows("Accounts (M4-13)"));
    assert!(!app.screen().shows("MCP & RemoteApprover"));
    assert!(!app.screen().shows("Updates & MaintenanceLock"));

    // Invalid QR code fails closed on the pairing screen (never enters chat).
    app.type_text("id:mobile-tunnel-input", "https://my-boki.example")?;
    app.type_text("id:mobile-pairing-code-input", "code-123")?;
    app.press("id:mobile-pair-connect-btn")?;
    app.wait_for("id:mobile-pairing-screen")?;
    assert!(!app.screen().shows("Connected"));

    // Real QR + loopback override pairs, reconciles live SQLite state, and enables single-shot approval.
    let loopback = format!("http://127.0.0.1:{}", addr.port());
    app.clear("id:mobile-tunnel-input")?;
    app.clear("id:mobile-pairing-code-input")?;
    app.type_text("id:mobile-tunnel-input", &loopback)?;
    app.type_text("id:mobile-pairing-code-input", &pairing.qr_uri)?;
    app.press("id:mobile-pair-connect-btn")?;
    app.wait_for("id:mobile-chat-screen")?;
    app.wait_for_within("id:mobile-approve-once", Duration::from_secs(5))?;
    app.wait_for_gone("id:mobile-reconcile-banner", Duration::from_secs(5))?;
    assert!(app.screen().enabled("id:mobile-approve-once")?);
    assert!(!app.screen().shows("Always allow (Desktop)"));

    // Single-shot approval commits straight into SQLite PersonalHostBridge.
    app.press("id:mobile-approve-once")?;
    app.wait_for_gone("id:mobile-approval-bar", Duration::from_secs(5))?;
    let run = RunId::new("run-main-101").map_err(|e| e.to_string())?;
    let pending = rt
        .block_on(bridge.pending_approval(&run))
        .map_err(|e| e.to_string())?;
    assert!(pending.is_none(), "expected SQLite approval to be cleared");

    // Sending a message settles through thread.send onto the Host workspace.
    app.type_text("id:mobile-composer-input", "Hello from mobile")?;
    app.press("id:mobile-send-btn")?;
    app.wait_for_within("Hello from mobile", Duration::from_secs(5))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snap = rt.block_on(bridge.snapshot()).map_err(|e| e.to_string())?;
        if snap.messages.iter().any(|m| m.text == "Hello from mobile") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "host workspace never received mobile message"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    // Desktop revocation pushes RevocationNotice and flips Mobile UI to Device revoked.
    let phone_ids = bridge.paired_phone_ids();
    assert_eq!(phone_ids.len(), 1);
    rt.block_on(bridge.revoke_phone(&phone_ids[0]))
        .map_err(|e| e.to_string())?;
    app.wait_for_within("id:mobile-revoked-banner", Duration::from_secs(5))?;
    rt.block_on(bridge.disable_remote());
    Ok(())
}

#[test]
fn headless_corgi_manual_clock_and_reduce_motion() -> Result<(), String> {
    #[component]
    fn Harness() -> impl IntoElement {
        let tick = signal(0u64);
        let started = now();
        view()
            .child(
                corgi_indicator()
                    .thread_id("task-1")
                    .is_main(false)
                    .status("needs_you")
                    .needs_you_reason("question")
                    .review_seq(0u64)
                    .status_text("Waiting for answer"),
            )
            .child(text(move || format!("elapsed_ms:{}", tick.get())))
            .child(
                nsh_base::button()
                    .test_id("sample")
                    .accessibility_label("Sample")
                    .on_press(move || {
                        tick.set(now().duration_since(started).as_millis() as u64);
                    })
                    .child(text("Sample")),
            )
    }

    let mut app = Headless::start(EngineConfig {
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        environment: Environment {
            reduce_motion: true,
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<Harness>())
    })
    .expect("start harness");

    app.wait_for("Needs your decision")?;
    app.run_for(Duration::from_millis(1200))?;
    app.press("id:sample")?;
    let shown = app
        .screen()
        .texts()
        .into_iter()
        .find_map(|t| {
            t.strip_prefix("elapsed_ms:")
                .and_then(|n| n.parse::<u64>().ok())
        })
        .ok_or("elapsed_ms label missing")?;
    assert!(shown >= 1200, "expected >= 1200ms, got {shown}ms");

    // Verify MaintenanceLock & MobileConnectionState guards at domain boundary.
    let mut state = BokiState {
        maintenance_lock: MaintenanceLockState::Draining {
            reason: "update".into(),
        },
        ..BokiState::default()
    };
    assert!(
        state
            .send_owner_message("thread-main", "hi", 10, false)
            .is_err()
    );
    state.maintenance_lock = MaintenanceLockState::Unlocked;
    state.mobile_connection = MobileConnectionState::Reconciling;
    assert!(
        state
            .decide_approval("thread-main", "appr-1", "approve-once", true)
            .is_err()
    );
    state.finish_foreground_reconcile();
    assert!(
        state
            .decide_approval("thread-main", "appr-1", "always-allow", true)
            .is_err()
    );
    assert!(
        state
            .decide_approval("thread-main", "appr-1", "approve-once", true)
            .is_ok()
    );
    Ok(())
}

#[test]
fn corgi_ready_for_review_switch_away_and_back_holds_static_without_stale_frame()
-> Result<(), String> {
    #[component]
    fn SwitchHarness() -> impl IntoElement {
        let on_a = signal(true);
        let thread_id = computed(move || {
            if on_a.get() {
                SharedString::from("task-a")
            } else {
                SharedString::from("task-b")
            }
        });
        let status = computed(move || {
            if on_a.get() {
                SharedString::from("ready_for_review")
            } else {
                SharedString::from("idle")
            }
        });
        view()
            .child(
                corgi_indicator()
                    .thread_id(thread_id)
                    .is_main(false)
                    .status(status)
                    .review_seq(5u64)
                    .status_text(move || {
                        if on_a.get() {
                            SharedString::from("Thread A")
                        } else {
                            SharedString::from("Thread B")
                        }
                    }),
            )
            .child(
                nsh_base::button()
                    .test_id("toggle-thread")
                    .accessibility_label("Toggle thread")
                    .on_press(move || on_a.set(!on_a.get_untracked()))
                    .child(text("Toggle thread")),
            )
    }

    let mut app = Headless::start(EngineConfig {
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        environment: Environment {
            reduce_motion: false,
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<SwitchHarness>())
    })
    .expect("start switch harness");

    // Advance partway into task-a's 1.6s ready-for-review playback (frame ~10), switch A -> B -> A.
    app.wait_for("Ready for review")?;
    app.run_for(Duration::from_millis(500))?;
    app.press("id:toggle-thread")?;
    app.wait_for("Thread B")?;
    app.press("id:toggle-thread")?;
    app.wait_for("Thread A")?;
    app.wait_for("Ready for review")?;

    // Verify superseded tick from gen 1 (frame 10) is ignored when returning to A on gen 3 (or 2).
    let key_a = PlaybackKey {
        thread_id: "task-a".into(),
        state: CorgiState::ReadyForReview,
        review_seq: 5,
    };
    let stale_tick = (
        1u64,
        CorgiFrameState::at_elapsed(key_a.clone(), 500, false, false),
    );
    assert_eq!(stale_tick.1.frame, 10);
    let active = select_display_frame(1, Some(&stale_tick), key_a.clone(), false, false);
    assert_eq!(active.frame, 10);
    let returned = select_display_frame(3, Some(&stale_tick), key_a, false, true);
    assert_eq!(returned.frame, 31);
    assert_eq!(
        returned.asset_path,
        "brand/boki/product/ready-for-review/static.png"
    );
    assert!(returned.holding_static);
    assert!(!returned.timer_active);
    Ok(())
}

#[test]
fn corgi_assets_bundle_covers_every_manifest_entry() {
    assert_eq!(CORGI_ASSETS.len(), 60);
    for state in [
        CorgiState::Idle,
        CorgiState::Working,
        CorgiState::NeedsYou,
        CorgiState::ReadyForReview,
    ] {
        let static_asset = corgi_image_asset(state.static_asset())
            .unwrap_or_else(|| panic!("missing static asset for {}", state.as_str()));
        assert!(
            static_asset
                .url
                .starts_with("asset:/@boki-app/brand/boki/product/")
        );
        if let Some(loop_path) = state.loop_asset() {
            assert!(corgi_image_asset(loop_path).is_some());
        }
        for frame in 0..state.frame_count() {
            let path = state.frame_asset(frame);
            assert!(
                corgi_image_asset(&path).is_some(),
                "missing frame asset {path}"
            );
        }
    }
}

#[test]
fn desktop_relay_superseded_banner_and_mobile_route_badge_render() -> Result<(), String> {
    #[component]
    fn RelaySupersededHarness() -> impl IntoElement {
        ensure_boki_theme();
        let initial = BokiState {
            desktop_tab: DesktopTab::Remote,
            relay_enabled: true,
            relay_state: RelayUiState::Superseded,
            ..BokiState::default()
        };
        let store = BokiStore::new_with_state(initial);
        provide_context(store);
        nsh_core::element::desktop::window().id("main").content(|| {
            view()
                .flex_1()
                .bg(move || nsh_base::theme().background)
                .child(boki_app::desktop::desktop_shell())
        })
    }

    let mut desktop = Headless::start(EngineConfig {
        viewport: Size::new(Points(1280.0), Points(820.0)),
        environment: Environment {
            os: Os::MacOs,
            ..Environment::default()
        },
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<RelaySupersededHarness>())
    })
    .expect("start desktop harness");
    desktop.wait_for("id:desktop-shell")?;
    desktop.wait_for("id:desktop-relay-superseded-banner")?;
    desktop.wait_for("id:desktop-remote-resume-relay-btn")?;
    desktop.wait_for("Superseded")?;

    #[component]
    fn MobileRouteHarness() -> impl IntoElement {
        ensure_boki_theme();
        let mut initial = BokiState::new_mobile_unpaired();
        initial.has_saved_mobile_pairing = true;
        initial.mobile_connection = MobileConnectionState::Ready;
        initial.mobile_route_label = Some("Tailnet".into());
        initial.mobile_screen = MobileScreen::Chat;
        let store = BokiStore::new_with_state(initial);
        provide_context(store);
        nsh_core::element::desktop::window().id("main").content(|| {
            view()
                .flex_1()
                .bg(move || nsh_base::theme().background)
                .child(boki_app::mobile::mobile_shell())
        })
    }

    let mut mobile = Headless::start(EngineConfig {
        viewport: Size::new(Points(390.0), Points(844.0)),
        environment: Environment {
            os: Os::Ios,
            ..Environment::default()
        },
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<MobileRouteHarness>())
    })
    .expect("start mobile harness");
    mobile.wait_for("id:mobile-shell")?;
    mobile.wait_for("id:mobile-route-badge")?;
    mobile.wait_for("Tailnet")?;
    Ok(())
}
