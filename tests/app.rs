//! Headless integration and domain tests for Boki (`nsh_testing::Headless` + manual `Clock`).

mod common;

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use boki_app::corgi::{
    CORGI_ASSETS, CORGI_FPS, CORGI_FRAME_MS, CorgiFrameState, CorgiInput, CorgiPlaybackMode,
    CorgiState, PlaybackKey, ReviewDedup, corgi_image_asset, corgi_indicator, resolve_corgi_state,
    select_display_frame,
};
use boki_app::store::{
    ApprovalChoice, ApprovalTier, BokiState, BokiStore, DesktopTab, HostReceipt,
    MaintenanceLockState, McpOwner, MessageAuthor, MessageKey, MobileConnectionState, MobileScreen,
    NeedsYouReason, PendingApproval, PendingRequestStatus, RETRY_WATCHDOG_MS, ReceiptReply,
    RelayUiState, RequestKey, ThreadKind, ThreadStatus, ThreadSummary, TurnId,
};
use boki_app::ui::ensure_boki_theme;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_core::time::{Clock, now};
use nsh_engine::{ColorScheme, EngineConfig, Environment, Points, Root, Size};
use nsh_testing::{DialogAnswer, Headless};

fn desktop_os() -> Os {
    if cfg!(target_os = "windows") {
        Os::Windows
    } else if cfg!(target_os = "linux") {
        Os::Linux
    } else {
        Os::MacOs
    }
}

fn desktop_engine(color_scheme: ColorScheme, reduce_motion: bool) -> Headless {
    Headless::start(EngineConfig {
        viewport: Size::new(Points(1280.0), Points(820.0)),
        environment: Environment {
            os: desktop_os(),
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

fn test_thread(id: &str, kind: ThreadKind, status: ThreadStatus) -> ThreadSummary {
    ThreadSummary {
        id: SharedString::from(id.to_owned()),
        title: SharedString::from(if kind == ThreadKind::Main {
            "Main".to_owned()
        } else {
            id.to_owned()
        }),
        subtitle: SharedString::default(),
        kind,
        status,
        needs_you_reason: None,
        review_seq: 0,
        unread: false,
        active_turn_id: None,
        runtime_label: "pi".into(),
        tool_gate_supported: true,
    }
}

fn test_pending_approval(approval_id: &str, turn_id: &str) -> PendingApproval {
    PendingApproval {
        approval_id: SharedString::from(approval_id.to_owned()),
        attempt_id: "attempt-1".into(),
        turn_id: TurnId::new(turn_id.to_owned()),
        tier: ApprovalTier::ToolGate,
        reason: NeedsYouReason::ToolApproval,
        actor: "Boki Main".into(),
        target: "write diagnostic.txt".into(),
        impact: "Single-shot approval test fixture.".into(),
        tool_name: Some("write".into()),
        choices: vec![
            ApprovalChoice {
                id: "approve-once".into(),
                label: "Approve once".into(),
                approve: true,
                desktop_only: false,
            },
            ApprovalChoice {
                id: "always-allow".into(),
                label: "Always allow".into(),
                approve: true,
                desktop_only: true,
            },
            ApprovalChoice {
                id: "reject".into(),
                label: "Reject".into(),
                approve: false,
                desktop_only: false,
            },
        ],
        allow_always_on_desktop: true,
    }
}

#[test]
fn three_identity_reply_turn_coalescing_and_receipt_watchdog() {
    let mut state = BokiState {
        active_thread_id: "thread-main".into(),
        threads: vec![
            test_thread("thread-main", ThreadKind::Main, ThreadStatus::Idle),
            test_thread(
                "thread-review-1",
                ThreadKind::Task,
                ThreadStatus::ReadyForReview,
            ),
        ],
        ..BokiState::default()
    };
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

    // A new process can submit identical text while the first receipt still exists.
    let (reopened_request, reopened_message) = BokiState::default()
        .send_owner_message(tid, "First note", 1_000, false)
        .expect("first send after restart");
    assert_ne!(req1, reopened_request);
    assert_ne!(msg1, reopened_message);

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
        app.wait_for_within("Ready", Duration::from_secs(5))?;
        assert!(!app.screen().shows("calendar.create_event"));
        assert!(
            !app.screen()
                .shows("Creates one calendar event for tomorrow at 09:00.")
        );

        // Nothing listens until the owner turns it on.
        app.wait_for("Ready")?;
        assert!(!app.screen().shows("Phone access on"));

        // Closing the window keeps Boki running and the draft in it.
        app.type_text("id:desktop-composer-input", "Draft message")?;
        assert!(app.screen().enabled("id:desktop-send-btn")?);
        app.press_window_close("main")?;
        assert!(!app.quit());
        assert!(!app.window_state("main")?.unwrap().visible);
        app.reopen()?;
        assert!(app.window_state("main")?.unwrap().visible);
        assert_eq!(app.window_ids()?, ["main"]);
        assert!(app.screen().enabled("id:desktop-send-btn")?);

        app.press("id:open-settings")?;
        app.wait_for("id:settings-page-general")?;
        app.press("id:nav-tab-automation")?;
        app.wait_for("id:boki-scene-nap")?;
        app.wait_for("id:schedule-new")?;
        app.press("id:nav-tab-updates")?;
        app.wait_for("id:desktop-updates-panel")?;
        app.press("id:nav-tab-remote")?;
        app.wait_for("id:desktop-remote-panel")?;
        assert!(app.screen().id("desktop-pairing-qr-card").is_err());
        app.press("id:desktop-remote-enable-switch")?;
        app.wait_for("id:desktop-pairing-qr-card")?;
        app.wait_for("id:desktop-tunnel-address-add-btn")?;
        let shown = app.screen().texts().join("\n");
        assert!(shown.contains("Send it to 127.0.0.1:"), "{shown}");

        // With an address the code is drawn, never spelled out, and copies whole.
        app.press("id:desktop-tunnel-address-add-btn")?;
        app.type_text(
            "id:desktop-remote-tunnel-input",
            "https://boki-desktop-test.example",
        )?;
        app.press("id:desktop-tunnel-save-btn")?;
        app.wait_for("id:desktop-pairing-qr")?;
        app.wait_for("Scan with your phone")?;
        assert!(!app.screen().texts().join("\n").contains("byok-remote://"));
        app.press("id:desktop-copy-pairing-uri")?;
        app.wait_for("Copied")?;
        assert!(
            app.screen()
                .clipboard()
                .is_some_and(|code| code.starts_with("byok-remote://v1/pair?"))
        );

        app.press("id:nav-tab-chat")?;
        app.wait_for("id:desktop-chat-view")?;
        app.wait_for("Phone access on")?;

        // Quitting waits until the Host has stopped.
        app.quit_request()?;
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        while !app.quit() {
            assert!(
                std::time::Instant::now() < deadline,
                "Host did not finish quitting"
            );
            app.wait(Duration::from_millis(25))?;
        }
    }
    Ok(())
}

fn harness_window(shell: impl Fn() -> nsh_core::element::AnyElement + 'static) -> impl IntoElement {
    nsh_core::element::desktop::window()
        .id("main")
        .content(move || {
            view()
                .flex_1()
                .bg(move || nsh_base::theme().background)
                .child(shell())
        })
}

fn start_harness<C: nsh_core::element::Component>(os: Os, width: f32) -> Headless
where
    C::Props: Default,
{
    Headless::start(EngineConfig {
        viewport: Size::new(Points(width), Points(820.0)),
        environment: Environment {
            os,
            ..Environment::default()
        },
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<C>())
    })
    .expect("start harness")
}

fn chat_state() -> BokiState {
    BokiState {
        tray_ready: true,
        active_thread_id: "thread-main".into(),
        threads: vec![
            test_thread("thread-main", ThreadKind::Main, ThreadStatus::Idle),
            test_thread("Plan the trip", ThreadKind::Task, ThreadStatus::NeedsYou),
        ],
        pending_approvals: HashMap::from([(
            "Plan the trip".into(),
            test_pending_approval("approval-1", "turn-1"),
        )]),
        ..BokiState::default()
    }
}

#[test]
fn the_chat_shows_the_face_of_the_bot_it_is_with() -> Result<(), String> {
    use boki_app::board::{Agent, Board};
    #[component]
    fn BotsHarness() -> impl IntoElement {
        ensure_boki_theme();
        let bots = [("boki", "Boki"), ("ada", "Ada"), ("ben", "Ben")];
        let mut slack = boki_app::messenger::State::default();
        slack.bot = "ada".into();
        slack.owner = Some("owner".into());
        slack.status = "connected".into();
        slack.saved = true;
        let mut locked = boki_app::messenger::State::default();
        locked.status = "key_store_locked".into();
        let mut unavailable = boki_app::messenger::State::default();
        unavailable.status = "key_store".into();
        let store = BokiStore::new_with_state(BokiState {
            messengers: std::collections::BTreeMap::from([
                ("slack", slack),
                ("wechat", locked),
                ("feishu", unavailable),
            ]),
            tray_ready: true,
            active_thread_id: "main-boki".into(),
            threads: bots
                .iter()
                .map(|(id, _)| {
                    test_thread(&format!("main-{id}"), ThreadKind::Main, ThreadStatus::Idle)
                })
                .collect(),
            board: Board {
                agents: bots
                    .iter()
                    .map(|(id, name)| Agent {
                        id: (*id).into(),
                        name: (*name).into(),
                        main: format!("main-{id}"),
                        standing: byok_bot_collaboration::rules::Standing::Active,
                        mode: byok_bot_collaboration::rules::Mode::Auto,
                        instructions: String::new(),
                    })
                    .collect(),
                thread_bots: bots
                    .iter()
                    .map(|(id, _)| (format!("main-{id}"), (*id).to_owned()))
                    .collect(),
                ..Board::default()
            },
            ..BokiState::default()
        });
        provide_context(store);
        harness_window(move || {
            view()
                .flex_1()
                .child(boki_app::desktop::desktop_shell())
                .children(bots.map(|(id, _)| {
                    nsh_base::button()
                        .test_id(&format!("open-{id}"))
                        .child(text(id))
                        .on_press(move || {
                            store.update(|s| s.active_thread_id = format!("main-{id}").into());
                        })
                }))
                .child(
                    nsh_base::button()
                        .test_id("work")
                        .child(text("work"))
                        .on_press(move || {
                            store.update(|s| {
                                for t in &mut s.threads {
                                    t.status = ThreadStatus::Working;
                                }
                            });
                        }),
                )
                .into_element()
        })
    }

    let faces = ["sprout", "tide", "momo", "pico", "luna"];
    let shown = |app: &Headless| {
        faces
            .into_iter()
            .filter(|f| app.screen().id(&format!("bot-header-face-{f}")).is_ok())
            .collect::<Vec<_>>()
    };
    let mut app = start_harness::<BotsHarness>(Os::MacOs, 1280.0);
    app.wait_for("id:boki-pet")?;
    app.press("id:open-ada")?;
    app.wait_for("id:bot-greeting-face")?;
    assert!(app.screen().id("boki-pet").is_err());

    app.press("id:work")?;
    app.wait_for_gone("id:bot-greeting-face", Duration::from_secs(1))?;
    let ada = shown(&app);
    assert_eq!(ada.len(), 1);
    assert!(app.screen().id("boki-corgi-image").is_err());
    app.press("id:open-ben")?;
    app.run_for(Duration::from_millis(100))?;
    let ben = shown(&app);
    assert_eq!(ben.len(), 1);
    assert_ne!(ada, ben);
    app.press("id:open-boki")?;
    app.wait_for("id:boki-corgi-image")?;
    assert!(shown(&app).is_empty());
    app.press("id:open-ada")?;
    app.press("id:open-settings")?;
    app.press("id:nav-tab-messaging")?;
    // Connecting always starts on Main. The platform remembers a private /switch choice.
    app.wait_for("id:messaging-tab-wechat")?;
    app.wait_for("id:messenger-retry")?;
    assert!(app.screen().id("messenger-remove").is_err());
    assert_eq!(
        app.screen().id("messenger-authorize").is_ok(),
        cfg!(target_os = "macos")
    );
    app.press("id:messaging-tab-feishu")?;
    app.wait_for("id:messenger-retry")?;
    assert!(app.screen().id("messenger-authorize").is_err());
    assert!(app.screen().id("messenger-remove").is_err());
    assert!(app.screen().id("messenger-connect").is_err());
    assert!(app.screen().id("messenger-bot").is_err());
    assert!(app.screen().id("messenger-platform").is_err());
    app.press("id:messaging-tab-slack")?;
    app.wait_for("id:messenger-bound >> text:Slack · Ada")?;
    app.wait_for("id:messenger-remove")?;
    assert!(app.screen().id("messenger-retry").is_err());
    assert!(app.screen().id("messenger-post").is_err());
    app.press("id:messaging-tab-telegram")?;
    app.wait_for("id:messenger-connect")?;
    app.press("id:messaging-tab-slack")?;
    app.wait_for("id:messenger-bound >> text:Slack · Ada")?;
    Ok(())
}

mod notices {
    use super::*;
    use boki_app::board::{Agent, Board};
    use byok_bot_collaboration::rules::{
        Attention, Audience, Mode, OutboxItem, OutboxState, Standing, Subject,
    };
    use byok_bot_collaboration::{BotId, PersonId, QuestionId, ThreadId};
    use nsh_core::element::on_host_event;
    use nsh_core::notifications::{Notification, NotificationCommand, NotificationEvent};
    use nsh_core::{Command, EventKind, EventPayload, PayloadValue, ROOT_ID};

    const TASK: &str = "Plan the trip";

    fn entry(thread: &str, subject: Subject, state: OutboxState) -> OutboxItem {
        OutboxItem {
            subject,
            owner: PersonId::new("owner").unwrap(),
            bot: BotId::new("boki").unwrap(),
            thread: ThreadId::new(thread).unwrap(),
            audience: Audience::DirectOwner,
            attention: Attention::L2,
            state,
            created_seq: 1,
            change_seq: 1,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn asks(state: OutboxState) -> OutboxItem {
        let question = QuestionId::new("question-1").unwrap();
        entry(TASK, Subject::Question { question }, state)
    }

    fn answers() -> OutboxItem {
        let turn = byok_bot_collaboration::TurnId::new("turn-1").unwrap();
        entry("thread-main", Subject::Answer { turn }, OutboxState::Open)
    }

    /// The Host's part: an answer in a chat that was read waits no more.
    struct Host(BokiStore);

    impl boki_app::store::StoreBackend for Host {
        fn read_chats(&self, threads: Vec<String>) {
            self.0.update(|s| {
                s.board
                    .inbox
                    .retain(|item| !threads.iter().any(|t| t == item.thread.as_str()));
            });
        }
    }

    /// The window on its Home page. What happens to it comes from outside, as an event of its
    /// name: a hidden window has no buttons.
    fn window(ready: bool) -> impl IntoElement {
        ensure_boki_theme();
        let store = BokiStore::new_with_state(BokiState {
            tray_ready: ready,
            desktop_tab: DesktopTab::Team,
            board: Board {
                agents: vec![Agent {
                    id: "boki".into(),
                    name: "Boki".into(),
                    main: "thread-main".into(),
                    standing: Standing::Active,
                    mode: Mode::Auto,
                    instructions: String::new(),
                }],
                thread_bots: ["thread-main", TASK]
                    .map(|id| (id.to_owned(), "boki".to_owned()))
                    .into(),
                ..Board::default()
            },
            ..chat_state()
        });
        store.attach_backend(std::rc::Rc::new(Host(store)));
        provide_context(store);
        harness_window(move || {
            boki_app::desktop::notices::install(store);
            let main = nsh_core::element::desktop::current_window();
            on_host_event("leave", move |_| main.hide());
            on_host_event("ready", move |_| store.update(|s| s.tray_ready = true));
            let changes: [(_, fn() -> OutboxItem); 3] = [
                ("asks", || asks(OutboxState::Open)),
                ("settled", || asks(OutboxState::Resolved)),
                ("answers", answers),
            ];
            for (name, item) in changes {
                on_host_event(name, move |_| {
                    store.update(|s| {
                        s.inbox_changes.push(item());
                        s.board.inbox.push(item());
                    });
                });
            }
            boki_app::desktop::desktop_shell().into_element()
        })
    }

    #[component]
    fn Ready() -> impl IntoElement {
        window(true)
    }

    #[component]
    fn Starting() -> impl IntoElement {
        window(false)
    }

    fn start<C: nsh_core::element::Component>() -> Result<Headless, String>
    where
        C::Props: Default,
    {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(1280.0), Points(820.0)),
            environment: Environment {
                os: Os::MacOs,
                notifications: true,
                ..Environment::default()
            },
            clock: Clock::manual(SystemTime::UNIX_EPOCH),
            ..EngineConfig::new(Root::of::<C>())
        })
        .map_err(|e| e.to_string())?;
        app.wait_for("id:home-page")?;
        Ok(app)
    }

    fn happens(app: &mut Headless, what: &str) -> Result<(), String> {
        app.send_host_event(what, nsh_core::JsonValue::Null)
    }

    fn focused(app: &mut Headless) -> Result<bool, String> {
        Ok(app.window_state("main")?.is_some_and(|w| w.focused))
    }

    /// What the app asked of the system's notifications since the last time.
    fn sent(app: &mut Headless) -> Vec<NotificationCommand> {
        let sent = app
            .screen()
            .commands()
            .iter()
            .filter_map(|(_, command)| match command {
                Command::Notification(command) => Some(command.clone()),
                _ => None,
            })
            .filter(|command| !matches!(command, NotificationCommand::Listen))
            .collect();
        app.clear_commands();
        sent
    }

    fn system_says(
        app: &mut Headless,
        fields: Vec<(&'static str, PayloadValue)>,
    ) -> Result<(), String> {
        app.engine().control().dispatch_event(
            ROOT_ID,
            EventKind::Notification,
            EventPayload::Map(fields),
        );
        app.run_for(Duration::from_millis(50))
    }

    /// The owner's answer to whether Boki may notify; the notification it then shows.
    fn allow(app: &mut Headless, permission: &str) -> Result<Vec<Notification>, String> {
        let commands = sent(app);
        let [NotificationCommand::Permission { id, ask: true }] = commands[..] else {
            panic!("one question for the permission: {commands:?}");
        };
        system_says(
            app,
            vec![
                (NotificationEvent::ID, PayloadValue::Number(f64::from(id))),
                (
                    NotificationEvent::PERMISSION,
                    PayloadValue::Str(permission.into()),
                ),
            ],
        )?;
        Ok(sent(app)
            .into_iter()
            .map(|command| match command {
                NotificationCommand::Show { notification, .. } => notification,
                other => panic!("a notification: {other:?}"),
            })
            .collect())
    }

    #[test]
    fn a_notification_tells_what_waits_while_the_owner_is_away() -> Result<(), String> {
        let mut app = start::<Ready>()?;
        happens(&mut app, "asks")?;
        assert_eq!(sent(&mut app), [], "the owner is looking at Boki");

        happens(&mut app, "leave")?;
        happens(&mut app, "asks")?;
        assert_eq!(
            allow(&mut app, "granted")?,
            [Notification::new(TASK, TASK, "Needs you")]
        );
        happens(&mut app, "settled")?;
        assert_eq!(sent(&mut app), [NotificationCommand::Close(TASK.into())]);

        happens(&mut app, "answers")?;
        assert_eq!(
            allow(&mut app, "granted")?,
            [Notification::new("thread-main", "Boki", "Answered you")]
        );

        happens(&mut app, "asks")?;
        assert_eq!(allow(&mut app, "denied")?, []);
        Ok(())
    }

    #[test]
    fn what_is_settled_before_the_owner_allows_notifications_is_not_shown() -> Result<(), String> {
        let mut app = start::<Ready>()?;
        happens(&mut app, "leave")?;
        happens(&mut app, "asks")?;
        let asked = sent(&mut app);
        let [NotificationCommand::Permission { id, ask: true }] = asked[..] else {
            panic!("one question for the permission: {asked:?}");
        };
        happens(&mut app, "settled")?;
        system_says(
            &mut app,
            vec![
                (NotificationEvent::ID, PayloadValue::Number(f64::from(id))),
                (
                    NotificationEvent::PERMISSION,
                    PayloadValue::Str("granted".into()),
                ),
            ],
        )?;
        assert_eq!(sent(&mut app), [NotificationCommand::Close(TASK.into())]);
        Ok(())
    }

    #[test]
    fn an_answer_waits_on_home_until_its_chat_is_read() -> Result<(), String> {
        let gone = Duration::from_secs(1);
        let mut app = start::<Ready>()?;
        happens(&mut app, "answers")?;
        app.wait_for("id:waiting-row")?;
        app.press("id:conv-bot")?;
        app.wait_for("id:desktop-chat-view")?;
        app.press("id:shell-all")?;
        app.wait_for("id:home-page")?;
        app.wait_for_gone("id:waiting-row", gone)?;

        // One that comes into the chat they look at is read at once.
        app.press("id:conv-bot")?;
        app.wait_for("id:desktop-chat-view")?;
        happens(&mut app, "answers")?;
        app.press("id:shell-all")?;
        app.wait_for("id:home-page")?;
        app.wait_for_gone("id:waiting-row", gone)?;
        Ok(())
    }

    #[test]
    fn a_pressed_notification_opens_its_conversation() -> Result<(), String> {
        let press = || vec![(NotificationEvent::PRESSED, PayloadValue::Str(TASK.into()))];
        let mut app = start::<Ready>()?;
        happens(&mut app, "leave")?;
        assert!(!focused(&mut app)?);
        system_says(&mut app, press())?;
        app.wait_for("id:side-approval-bar")?;
        assert!(focused(&mut app)?);
        let closed = sent(&mut app);
        assert!(
            closed.contains(&NotificationCommand::Close(TASK.into())),
            "{closed:?}"
        );

        let mut app = start::<Starting>()?;
        system_says(&mut app, press())?;
        app.wait_for("id:home-page")?;
        happens(&mut app, "ready")?;
        app.wait_for("id:side-approval-bar")
    }
}

#[test]
fn an_update_holds_the_message_box_and_keeps_the_draft() -> Result<(), String> {
    #[component]
    fn UpdateHarness() -> impl IntoElement {
        ensure_boki_theme();
        let store = BokiStore::new_with_state(chat_state());
        provide_context(store);
        harness_window(move || {
            view()
                .flex_1()
                .child(boki_app::desktop::desktop_shell())
                .children([true, false].map(|draining| {
                    nsh_base::button()
                        .test_id(if draining { "drain" } else { "unlock" })
                        .child(text(if draining { "drain" } else { "unlock" }))
                        .on_press(move || {
                            store.set_maintenance_lock(if draining {
                                MaintenanceLockState::Draining {
                                    reason: "updating".into(),
                                }
                            } else {
                                MaintenanceLockState::Unlocked
                            });
                        })
                }))
                .into_element()
        })
    }

    let mut app = start_harness::<UpdateHarness>(Os::MacOs, 1280.0);
    app.wait_for("id:desktop-composer-input")?;
    app.type_text("id:desktop-composer-input", "Draft message")?;
    assert!(app.screen().enabled("id:desktop-send-btn")?);
    app.wait_for("id:boki-scene-wiggle")?;
    assert!(app.screen().id("boki-corgi-image").is_err());
    app.press("id:boki-pet")?;
    app.wait_for("id:boki-scene-love")?;
    app.run_for(Duration::from_millis(2050))?;
    app.wait_for("id:boki-scene-wiggle")?;
    assert_eq!(
        app.screen().input_text("id:desktop-composer-input")?,
        Some("Draft message")
    );
    app.press("id:drain")?;
    app.wait_for("id:desktop-maintenance-banner")?;
    assert!(!app.screen().enabled("id:desktop-send-btn")?);
    app.press("id:unlock")?;
    app.wait_for_gone("id:desktop-maintenance-banner", Duration::from_secs(1))?;
    assert!(app.screen().enabled("id:desktop-send-btn")?);
    app.press("id:desktop-send-btn")?;
    app.wait_for("id:desktop-message-list")?;
    assert!(app.screen().id("boki-pet").is_err());
    app.wait_for("Draft message")?;
    app.wait_for("Sending…")?;
    Ok(())
}

#[test]
fn only_the_computer_offers_always_allow() -> Result<(), String> {
    #[component]
    fn AskHarness() -> impl IntoElement {
        ensure_boki_theme();
        let phone = boki_app::ui::is_mobile_platform();
        let store = BokiStore::new_with_state(BokiState {
            has_saved_mobile_pairing: phone,
            mobile_connection: MobileConnectionState::Ready,
            mobile_screen: MobileScreen::Threads,
            ..chat_state()
        });
        provide_context(store);
        harness_window(move || {
            if phone {
                boki_app::mobile::mobile_shell().into_element()
            } else {
                boki_app::desktop::desktop_shell().into_element()
            }
        })
    }

    let mut desktop = start_harness::<AskHarness>(Os::MacOs, 1280.0);
    desktop.wait_for("id:shell-all")?;
    desktop.press("id:shell-all")?;
    desktop.wait_for("Plan the trip")?;
    desktop.press("Plan the trip")?;
    desktop.wait_for("id:desktop-approval-bar")?;
    desktop.wait_for("write diagnostic.txt")?;
    desktop.wait_for("id:desktop-approve-always-allow")?;
    desktop.press("id:desktop-approve-reject")?;
    desktop.wait_for_gone("id:desktop-approval-bar", Duration::from_secs(1))?;
    desktop.wait_for("Not allowed: write diagnostic.txt")?;

    let mut phone = start_harness::<AskHarness>(Os::Ios, 390.0);
    phone.wait_for("Plan the trip")?;
    phone.press("Plan the trip")?;
    phone.wait_for("id:mobile-approval-bar")?;
    phone.wait_for("id:mobile-approve-once")?;
    assert!(phone.screen().id("boki-pet").is_err());
    assert!(!phone.screen().shows("Always allow"));
    assert!(phone.screen().id("mobile-approve-choice").is_err());
    phone.press("id:mobile-chat-back")?;
    phone.wait_for("id:mobile-threads-screen")?;
    phone.press("Boki")?;
    phone.wait_for("id:boki-scene-wiggle")?;
    phone.press("id:boki-pet")?;
    phone.wait_for("id:boki-scene-love")?;
    phone.press("id:mobile-chat-back")?;
    phone.wait_for_gone("id:boki-scene-love", Duration::from_secs(1))?;
    Ok(())
}

#[test]
fn a_bots_other_chats_open_beside_its_main_one() -> Result<(), String> {
    use boki_app::board::{Agent, Board, ThreadInfo};
    #[component]
    fn SideHarness() -> impl IntoElement {
        ensure_boki_theme();
        let bots = [("boki", "Boki"), ("ada", "Ada")];
        let chat = |id: &str, bot: &str| (id.to_owned(), bot.to_owned());
        let info = |id: &str, title: &str| {
            let info = ThreadInfo {
                title: title.to_owned(),
                open: true,
                model: None,
                last: None,
                review: None,
            };
            (id.to_owned(), info)
        };
        let mut trip = test_thread(
            "Boki · Plan the trip",
            ThreadKind::Task,
            ThreadStatus::NeedsYou,
        );
        trip.id = "trip".into();
        let mut notes = test_thread("Ada · Tidy the notes", ThreadKind::Task, ThreadStatus::Idle);
        notes.id = "notes".into();
        let store = BokiStore::new_with_state(BokiState {
            tray_ready: true,
            active_thread_id: "main-boki".into(),
            threads: vec![
                test_thread("main-boki", ThreadKind::Main, ThreadStatus::Idle),
                test_thread("main-ada", ThreadKind::Main, ThreadStatus::Idle),
                trip,
                notes,
            ],
            pending_approvals: HashMap::from([(
                "trip".into(),
                test_pending_approval("approval-1", "turn-1"),
            )]),
            board: Board {
                agents: bots
                    .iter()
                    .map(|(id, name)| Agent {
                        id: (*id).into(),
                        name: (*name).into(),
                        main: format!("main-{id}"),
                        standing: byok_bot_collaboration::rules::Standing::Active,
                        mode: byok_bot_collaboration::rules::Mode::Auto,
                        instructions: String::new(),
                    })
                    .collect(),
                thread_bots: [
                    chat("main-boki", "boki"),
                    chat("main-ada", "ada"),
                    chat("trip", "boki"),
                    chat("notes", "ada"),
                ]
                .into(),
                thread_info: [
                    info("trip", "Plan the trip"),
                    info("notes", "Tidy the notes"),
                ]
                .into(),
                ..Board::default()
            },
            ..BokiState::default()
        });
        provide_context(store);
        harness_window(move || {
            view()
                .flex_1()
                .child(boki_app::desktop::desktop_shell())
                .child(text(move || {
                    store.read(|s| {
                        let sent: Vec<_> = s
                            .pending_requests
                            .iter()
                            .map(|r| format!("{}: {}", r.thread_id, r.text))
                            .collect();
                        SharedString::from(format!("sent [{}]", sent.join(", ")))
                    })
                }))
                .into_element()
        })
    }

    let gone = Duration::from_secs(1);
    let mut app = start_harness::<SideHarness>(Os::MacOs, 1280.0);
    app.wait_for("id:desktop-composer-input")?;
    app.type_text("id:desktop-composer-input", "For the main chat")?;

    // Only this bot's other chats are in the list, and one opens in the list's place.
    app.press("id:inspector-toggle")?;
    app.wait_for("id:thread-list")?;
    assert!(!app.screen().shows("Tidy the notes"));
    app.press("id:thread-row")?;
    app.wait_for("id:side-composer-input")?;
    assert!(app.screen().id("thread-list").is_err());

    // The main chat stands where it was, with its own draft and without the other's question.
    assert_eq!(
        app.screen().input_text("id:desktop-composer-input")?,
        Some("For the main chat")
    );
    app.wait_for("id:side-approval-bar")?;
    assert!(app.screen().id("desktop-approval-bar").is_err());
    app.press("id:side-approve-reject")?;
    app.wait_for_gone("id:side-approval-bar", gone)?;

    app.type_text("id:side-composer-input", "Leave on Friday")?;
    app.press("id:side-send-btn")?;
    app.wait_for("sent [trip: Leave on Friday]")?;
    app.press("id:desktop-send-btn")?;
    app.wait_for("sent [trip: Leave on Friday, main-boki: For the main chat]")?;

    app.press("id:side-back")?;
    app.wait_for("id:thread-list")?;
    app.press("id:thread-row")?;
    app.wait_for("id:side-chat")?;

    // Closed and opened again, the chat is still there; another bot has its own.
    app.press("id:inspector-close")?;
    app.wait_for_gone("id:side-chat", gone)?;
    app.press("id:inspector-toggle")?;
    app.wait_for("id:side-chat")?;
    app.press("Ada")?;
    app.wait_for_gone("id:side-chat", gone)?;
    app.wait_for("Tidy the notes")?;

    // From anywhere else it opens beside the main chat of its bot.
    app.press("id:shell-all")?;
    app.wait_for("id:home-page")?;
    app.press("Boki · Plan the trip")?;
    app.wait_for("id:side-chat")?;
    app.wait_for("Plan the trip")?;
    app.wait_for("id:desktop-chat-view")?;
    app.wait_for("For the main chat")?;
    app.wait_for("Leave on Friday")?;
    Ok(())
}

#[test]
fn search_reaches_chats_and_settings_from_the_keyboard() -> Result<(), String> {
    #[component]
    fn SearchHarness() -> impl IntoElement {
        ensure_boki_theme();
        provide_context(BokiStore::new_with_state(chat_state()));
        harness_window(|| boki_app::desktop::desktop_shell().into_element())
    }

    let mut app = start_harness::<SearchHarness>(Os::MacOs, 1280.0);
    app.wait_for("id:desktop-shell")?;
    app.press_key("Meta+k")?;
    app.wait_for("id:desktop-quick-dialog")?;
    app.type_text("id:desktop-quick-dialog", "skills")?;
    app.press_key("Enter")?;
    app.wait_for("id:desktop-skills-panel")?;
    app.press_key("Meta+k")?;
    app.wait_for("id:desktop-quick-dialog")?;
    app.type_text("id:desktop-quick-dialog", "trip")?;
    app.press_key("Enter")?;
    app.wait_for("id:desktop-approval-bar")?;
    app.press_key("Meta+k")?;
    app.wait_for("id:desktop-quick-dialog")?;
    app.press_key("Escape")?;
    app.wait_for_gone("id:desktop-quick-dialog", Duration::from_secs(5))?;
    app.press_key("Meta+n")?;
    app.wait_for("id:bot-dialog")?;
    app.press_key("Escape")?;
    app.wait_for_gone("id:bot-dialog", Duration::from_secs(5))?;
    Ok(())
}

#[test]
fn a_scanned_code_fills_the_form_and_pairs_nothing_by_itself() -> Result<(), String> {
    #[component]
    fn LinkHarness() -> impl IntoElement {
        ensure_boki_theme();
        let store = BokiStore::new_with_state(BokiState::new_mobile_unpaired());
        provide_context(store);
        harness_window(move || {
            view()
                .flex_1()
                .child(boki_app::mobile::mobile_shell())
                .child(
                    nsh_base::button()
                        .test_id("scan")
                        .child(text("scan"))
                        .on_press(move || {
                            store.receive_pairing_link("byok-remote://v1/pair?x=1".to_owned());
                        }),
                )
                .into_element()
        })
    }

    let mut app = start_harness::<LinkHarness>(Os::Ios, 390.0);
    app.wait_for("id:mobile-pairing-screen")?;
    app.wait_for("id:boki-scene-welcome")?;
    assert!(!app.screen().enabled("id:mobile-pair-connect-btn")?);
    app.press("id:scan")?;
    assert_eq!(
        app.screen().input_text("id:mobile-pairing-code-input")?,
        Some("byok-remote://v1/pair?x=1")
    );
    assert!(app.screen().enabled("id:mobile-pair-connect-btn")?);
    app.wait_for("id:mobile-pairing-screen")?;
    Ok(())
}

#[test]
fn mobile_shell_reconciliation_and_no_admin_controls() -> Result<(), String> {
    use boki_app::bridge::{MemorySecrets, PersonalHostBridge, PersonalHostConfig, RuntimeSource};
    use byok_kernel::TenantId;
    use byok_wire::direct_channel::HostKeys;
    use byok_wire::hpke::P256PrivateKey;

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
    let cfg = PersonalHostConfig::new(root, "boki-desktop", tenant)
        .with_runtime_source(RuntimeSource::Candidates(vec![common::gated_candidate(
            "pi",
        )]))
        .with_fallback_selection(common::device_default_target("pi"));
    let bridge = std::sync::Arc::new(
        PersonalHostBridge::open(cfg, host_keys, sign, Box::new(MemorySecrets::default()))
            .map_err(|e| e.to_string())?,
    );
    let (addr, pairing) = rt.block_on(async {
        bridge.bootstrap_host().await.map_err(|e| e.to_string())?;
        bridge
            .submit_owner_message(
                "thread-main",
                "rk-mob-ui-1",
                None,
                "Approve [[gate]]",
                byok_remote::now_unix_ms(),
            )
            .await
            .map_err(|e| e.to_string())?;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let snap = bridge.snapshot().await.map_err(|e| e.to_string())?;
            if !snap.pending_approvals.is_empty() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err("real ToolGate approval never arrived".to_owned());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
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
    assert!(!app.screen().shows("Always allow"));
    for admin in ["Accounts", "Models", "Skills", "Plugins", "Connections"] {
        assert!(!app.screen().shows(admin), "{admin} on a phone");
    }

    // Invalid QR code fails closed on the pairing screen (never enters chat).
    app.press("id:mobile-add-address-btn")?;
    app.type_text("id:mobile-tunnel-input", "https://my-boki.example")?;
    app.type_text("id:mobile-pairing-code-input", "code-123")?;
    app.press("id:mobile-pair-connect-btn")?;
    app.wait_for("id:mobile-pairing-error")?;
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
    assert!(!app.screen().shows("Always allow"));

    // Single-shot approval commits straight into SQLite PersonalHostBridge.
    app.press("id:mobile-approve-once")?;
    app.wait_for_gone("id:mobile-approval-bar", Duration::from_secs(5))?;
    let snap = rt.block_on(bridge.snapshot()).map_err(|e| e.to_string())?;
    assert!(
        snap.pending_approvals.is_empty(),
        "expected SQLite approval to be cleared"
    );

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
    rt.block_on(bridge.shutdown());
    Ok(())
}

#[test]
fn headless_corgi_manual_clock_and_reduce_motion() -> Result<(), String> {
    #[component]
    fn Harness() -> impl IntoElement {
        ensure_boki_theme();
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

    app.wait_for("Needs you")?;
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
        active_thread_id: "thread-main".into(),
        threads: vec![test_thread(
            "thread-main",
            ThreadKind::Main,
            ThreadStatus::NeedsYou,
        )],
        pending_approvals: [(
            SharedString::from("thread-main"),
            test_pending_approval("appr-1", "turn-1"),
        )]
        .into_iter()
        .collect(),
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
        ensure_boki_theme();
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
    app.wait_for("Ready for you")?;
    app.run_for(Duration::from_millis(500))?;
    app.press("id:toggle-thread")?;
    app.wait_for("Thread B")?;
    app.press("id:toggle-thread")?;
    app.wait_for("Thread A")?;
    app.wait_for("Ready for you")?;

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
    let scenes = ["wiggle", "love", "welcome", "thinking", "search", "nap"];
    assert_eq!(CORGI_ASSETS.len(), 60 + scenes.len() * 2 + 1);
    assert!(corgi_image_asset("brand/boki/product/tray.png").is_some());
    for scene in scenes {
        for ext in ["webp", "png"] {
            let path = format!("brand/boki/product/scenes/{scene}.{ext}");
            assert!(corgi_image_asset(&path).is_some(), "missing {path}");
        }
    }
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
            active_thread_id: "thread-main".into(),
            threads: vec![test_thread(
                "thread-main",
                ThreadKind::Main,
                ThreadStatus::Idle,
            )],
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
            os: desktop_os(),
            ..Environment::default()
        },
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<RelaySupersededHarness>())
    })
    .expect("start desktop harness");
    desktop.wait_for("id:desktop-shell")?;
    desktop.wait_for("id:desktop-relay-superseded-banner")?;
    desktop.wait_for("id:desktop-remote-resume-relay-btn")?;
    desktop.wait_for("Boki is connected from another computer")?;

    #[component]
    fn MobileRouteHarness() -> impl IntoElement {
        ensure_boki_theme();
        let mut initial = BokiState::new_mobile_unpaired();
        initial.active_thread_id = "thread-main".into();
        initial.threads = vec![test_thread(
            "thread-main",
            ThreadKind::Main,
            ThreadStatus::Idle,
        )];
        initial.has_saved_mobile_pairing = true;
        initial.mobile_connection = MobileConnectionState::Ready;
        initial.mobile_route_label = Some("Tailnet".into());
        initial.mobile_screen = MobileScreen::Pairing;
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
    mobile.wait_for("On the same network")?;
    Ok(())
}

#[test]
fn desktop_initializing_state_has_no_demo_placeholders_and_mobile_toast_is_top_anchored() {
    let default = BokiState::default();
    assert!(default.threads.is_empty());
    assert!(default.messages.is_empty());
    assert!(default.pending_approvals.is_empty());
    assert!(default.providers.is_empty());
    assert!(default.accounts.is_empty());
    assert!(default.skills.is_empty());
    assert!(default.plugins.is_empty());
    assert!(default.mcp_servers.is_empty());
    assert!(default.mcp_allowlist.is_empty());
    let progress = boki_app::store::Progress::default();
    assert!(progress.live_steps.is_empty());
    assert!(progress.todos_by_turn.is_empty());
    assert!(default.paired_phones.is_empty());
    assert!(!default.tray_ready);

    let init = BokiState::new_desktop_initializing();
    assert_eq!(init, default);

    let mobile_classes = nsh_design::toaster_overlay_classes(nsh_base::Anchor::TopCenter);
    assert!(mobile_classes.contains("top-0"));
    assert!(!mobile_classes.contains("bottom-0"));
    let desktop_classes = nsh_design::toaster_overlay_classes(nsh_base::Anchor::BottomRight);
    assert!(desktop_classes.contains("bottom-0"));
}

#[test]
fn file_secrets_permissions_symlink_and_host_key_persistence() -> Result<(), String> {
    use boki_app::bridge::{FileSecrets, load_or_generate_host_keys};
    use byok_device::identity::Secrets;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::TempDir::new().map_err(|e| e.to_string())?;
    let root = tmp.path().canonicalize().map_err(|e| e.to_string())?;
    let secrets_dir = root.join("secrets");

    let secrets = FileSecrets::open(&secrets_dir).map_err(|e| e.to_string())?;
    assert_eq!(secrets.file(), Some(secrets_dir.as_path()));
    #[cfg(unix)]
    {
        let dir_mode = std::fs::metadata(&secrets_dir)
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    secrets
        .write("api.key.test", b"secret-one")
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    for entry in std::fs::read_dir(&secrets_dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let mode = entry
            .metadata()
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(
        secrets.read("api.key.test").map_err(|e| e.to_string())?,
        Some(b"secret-one".to_vec())
    );
    secrets
        .write("api.key.test", b"secret-two")
        .map_err(|e| e.to_string())?;
    let (_, keys_first) = load_or_generate_host_keys(&secrets).map_err(|e| e.to_string())?;
    let host_id_first = keys_first.identity().id();
    drop(secrets);

    // Reopen and confirm atomic persistence of secrets and exact HostKeyId.
    let reopened = FileSecrets::open(&secrets_dir).map_err(|e| e.to_string())?;
    assert_eq!(
        reopened.read("api.key.test").map_err(|e| e.to_string())?,
        Some(b"secret-two".to_vec())
    );
    let (_, keys_second) = load_or_generate_host_keys(&reopened).map_err(|e| e.to_string())?;
    assert_eq!(keys_second.identity().id(), host_id_first);

    reopened.delete("api.key.test").map_err(|e| e.to_string())?;
    assert_eq!(
        reopened.read("api.key.test").map_err(|e| e.to_string())?,
        None
    );

    #[cfg(unix)]
    {
        // Planted symlink must fail closed.
        let target = root.join("outside.txt");
        std::fs::write(&target, b"do-not-read").map_err(|e| e.to_string())?;
        let mut hex = String::from("s-");
        for byte in "symlink.key".as_bytes() {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
        }
        std::os::unix::fs::symlink(&target, secrets_dir.join(hex)).map_err(|e| e.to_string())?;
        let err = reopened
            .read("symlink.key")
            .expect_err("symlink secret must fail closed");
        assert!(matches!(
            err,
            byok_platform::key_store::KeyStoreError::Refused(_)
        ));
    }

    // Corrupt Host key material fails closed instead of silently regenerating.
    let bad_dir = root.join("bad-secrets");
    let bad_secrets = FileSecrets::open(&bad_dir).map_err(|e| e.to_string())?;
    bad_secrets
        .write(boki_app::bridge::HOST_KEYS_SECRET_NAME, b"too-short")
        .map_err(|e| e.to_string())?;
    assert!(load_or_generate_host_keys(&bad_secrets).is_err());
    Ok(())
}

fn write_sample_skill(dir: &std::path::Path, name: &str, description: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let skill_md = format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n");
    std::fs::write(dir.join("SKILL.md"), skill_md).map_err(|e| e.to_string())?;
    Ok(())
}

fn write_sample_plugin(dir: &std::path::Path, name: &str, version: &str) -> Result<(), String> {
    use byok_device::plugins::{MCP_SCHEMA_1_1_0, PLUGIN_SCHEMA_1_1_0};
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let manifest = serde_json::json!({
        "$schema": PLUGIN_SCHEMA_1_1_0,
        "name": name,
        "version": version,
        "description": "Sample plugin for round-trip verification",
    });
    std::fs::write(dir.join("plugin.json"), manifest.to_string()).map_err(|e| e.to_string())?;
    write_sample_skill(&dir.join("skills/hello"), "hello", "Hello plugin skill")?;
    let mcp = serde_json::json!({
        "$schema": MCP_SCHEMA_1_1_0,
        "mcpServers": {
            "plugin-docs": {
                "type": "streamable-http",
                "url": "https://plugin-docs.example/mcp"
            }
        }
    });
    std::fs::write(dir.join("mcp.json"), mcp.to_string()).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("hooks.json"), "{}").map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn nsh_json_enforces_adr_0001_zero_network_and_no_ota_capabilities() {
    let raw = include_str!("../nsh.json");
    let cfg: serde_json::Value = serde_json::from_str(raw).expect("parse nsh.json");
    assert_eq!(cfg["singleInstance"], true);
    assert_eq!(cfg["icon"].as_str(), Some("brand/boki/icon.svg"));
    let icon_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("brand/boki/icon.svg");
    let svg = std::fs::read_to_string(&icon_path).expect("read brand/boki/icon.svg");
    assert!(svg.trim_start().starts_with("<svg"), "icon must be SVG");

    let caps = cfg["capabilities"]
        .as_object()
        .expect("capabilities must be explicitly declared");
    assert_eq!(caps["speech"], true);
    assert_eq!(caps["notifications"], true);
    assert_eq!(
        caps["webview"],
        serde_json::json!({"hosts":[],"runtimeOrigin":true})
    );
    for forbidden in ["network", "process", "fs", "host"] {
        assert!(
            !caps.contains_key(forbidden),
            "ADR-0001 forbids capability `{forbidden}` in nsh.json"
        );
    }
    assert_eq!(
        caps["openUrl"],
        serde_json::json!({ "schemes": ["https"] }),
        "ADR-0001 opens https links alone"
    );
    assert!(
        cfg.get("extensions").is_none(),
        "ADR-0001 forbids extensions in nsh.json"
    );
    if let Some(updater) = cfg.get("updater") {
        assert!(
            updater.get("packages").is_none(),
            "ADR-0001 forbids .nshpkg OTA updater.packages"
        );
    }
}

#[test]
fn device_subsystems_round_trip_and_restart_persistence() -> Result<(), String> {
    use boki_app::bridge::{
        FileSecrets, PersonalHostBridge, PersonalHostConfig, SharedSecrets,
        load_or_generate_host_keys,
    };
    use boki_app::store::ProviderKeyState;
    use byok_brain::{AccountConfig, AccountIdentity, Descriptor};
    use byok_kernel::{Executor, TenantId};
    use std::sync::Arc;

    let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    let tmp = tempfile::TempDir::new().map_err(|e| e.to_string())?;
    let root = tmp.path().canonicalize().map_err(|e| e.to_string())?;
    let secrets_dir = root.join("secrets");

    let ext_skill = root.join("ext-skill");
    write_sample_skill(&ext_skill, "daily-notes", "Summarize daily notes")?;
    let boot_skill = root.join("device/skills/boot-skill");
    write_sample_skill(&boot_skill, "boot-skill", "Loaded at boot")?;
    let plugin_dir = root.join("sample-plugin-src");
    write_sample_plugin(&plugin_dir, "sample-plugin", "1.2.3")?;

    let descriptor = Descriptor {
        id: Executor::new("demo-rt").map_err(|e| e.to_string())?,
        steer: false,
        resume: false,
        mcp_servers: true,
        tool_gate: true,
        provider_key: true,
        effort: false,
        instructions: true,
        file_scope: true,
        read_only: true,
        provider: true,
        usage_per_request: false,
        subscription: false,
        images: false,
        skills: true,
        search: false,
        search_capability: None,
        accounts: Some(AccountConfig {
            config_dir_env: "DEMO_RT_HOME".to_owned(),
            keychain_service_prefix: None,
            login_args: vec!["login".to_owned()],
            login_origins: vec!["https://auth.example".to_owned()],
            usage_probe: false,
        }),
        prepare_input: false,
        only_without_asking: false,
    };

    let open_bridge =
        || -> Result<(PersonalHostBridge, byok_wire::direct_channel::HostKeyId), String> {
            let file_secrets =
                Arc::new(FileSecrets::open(&secrets_dir).map_err(|e| e.to_string())?);
            let shared = SharedSecrets::new(file_secrets);
            let (sign, host_keys) =
                load_or_generate_host_keys(&shared).map_err(|e| e.to_string())?;
            let host_id = host_keys.identity().id();
            let tenant = TenantId::new("tenant-boki-device").map_err(|e| e.to_string())?;
            let cfg = PersonalHostConfig::new(root.clone(), "boki-desktop", tenant)
                .with_account_descriptors(vec![descriptor.clone()]);
            let bridge = PersonalHostBridge::open(cfg, host_keys, sign, Box::new(shared))
                .map_err(|e| e.to_string())?;
            Ok((bridge, host_id))
        };

    let (bridge, host_id_1) = open_bridge()?;

    // Accounts: allocate, commit, pause, verify projection.
    let pending = bridge
        .accounts()
        .allocate("demo-rt")
        .map_err(|e| e.to_string())?;
    let managed = bridge
        .accounts()
        .commit(
            &pending,
            AccountIdentity {
                email: Some("owner@example.com".to_owned()),
                ..AccountIdentity::default()
            },
            Some("Work Account"),
            None,
        )
        .map_err(|e| e.to_string())?;
    let pending_personal = bridge
        .accounts()
        .allocate("demo-rt")
        .map_err(|e| e.to_string())?;
    let personal = bridge
        .accounts()
        .commit(
            &pending_personal,
            AccountIdentity {
                email: Some("personal@example.com".to_owned()),
                ..AccountIdentity::default()
            },
            Some("Personal Account"),
            None,
        )
        .map_err(|e| e.to_string())?;
    let work_home = bridge
        .accounts()
        .resolve_for_launch("demo-rt", &managed.id)
        .unwrap();
    let personal_home = bridge
        .accounts()
        .resolve_for_launch("demo-rt", &personal.id)
        .unwrap();
    assert_ne!(work_home, personal_home);
    std::fs::write(work_home.join("fixture"), "work").map_err(|e| e.to_string())?;
    assert!(!personal_home.join("fixture").exists());
    bridge
        .set_account_paused("demo-rt", &managed.id, true)
        .map_err(|e| e.to_string())?;
    bridge
        .rename_account("demo-rt", &managed.id, "Primary Work")
        .map_err(|e| e.to_string())?;

    // Providers: save with key across supported protocols, verify secret is never projected and
    // unknown protocol fails closed.
    let provider_secret = "sk-boki-never-expose-987654";
    bridge
        .save_provider(
            "openai-main",
            "openai-chat",
            "https://api.openai.com/v1",
            "gpt-4.1",
            provider_secret,
        )
        .map_err(|e| e.to_string())?;
    bridge
        .save_provider(
            "anthropic-main",
            "anthropic-messages",
            "https://api.anthropic.com/v1",
            "claude-sonnet-4-5",
            "",
        )
        .map_err(|e| e.to_string())?;
    bridge
        .save_provider(
            "responses-main",
            "openai-responses",
            "https://api.openai.com/v1",
            "gpt-4.1",
            "",
        )
        .map_err(|e| e.to_string())?;
    bridge
        .save_provider(
            "google-main",
            "google-generative-ai",
            "https://generativelanguage.googleapis.com/v1beta",
            "gemini-2.5-pro",
            "",
        )
        .map_err(|e| e.to_string())?;
    assert!(
        bridge
            .save_provider(
                "bad-proto",
                "custom-proto",
                "https://bad.example/v1",
                "m",
                "",
            )
            .is_err(),
        "unsupported protocol must fail closed"
    );

    // Skills: pin external skill.
    bridge
        .pin_skill("daily-notes", &ext_skill)
        .map_err(|e| e.to_string())?;

    // RemoteMcpStore: register with bearer token + allowlist tool.
    let mcp_secret = "mcp-bearer-never-expose-456";
    bridge
        .add_remote_mcp("docs", "https://mcp.example/mcp", Some(mcp_secret))
        .map_err(|e| e.to_string())?;
    bridge
        .allow_mcp_tool("https://mcp.example/mcp", "search_docs")
        .map_err(|e| e.to_string())?;

    // Plugins: install package and capture diagnostics (hooks.json).
    let diagnostics = bridge
        .install_plugin(&plugin_dir)
        .map_err(|e| e.to_string())?;
    assert!(diagnostics.iter().any(|d| d.contains("hooks.json")));

    let snap1 = rt.block_on(bridge.snapshot()).map_err(|e| e.to_string())?;
    let debug_dump = format!("{snap1:?}");
    assert!(!debug_dump.contains(provider_secret));
    assert!(!debug_dump.contains(mcp_secret));
    assert!(
        snap1
            .accounts
            .iter()
            .any(|a| a.id == managed.id && a.paused && !a.active)
    );
    assert!(snap1.providers.iter().any(|p| p.name == "openai-main"
        && p.protocol == "openai-chat"
        && p.key_state == ProviderKeyState::Stored));
    assert!(
        snap1
            .providers
            .iter()
            .any(|p| p.name == "anthropic-main" && p.protocol == "anthropic-messages")
    );
    assert!(
        snap1
            .providers
            .iter()
            .any(|p| p.name == "responses-main" && p.protocol == "openai-responses")
    );
    assert!(
        snap1
            .providers
            .iter()
            .any(|p| p.name == "google-main" && p.protocol == "google-generative-ai")
    );
    assert!(snap1.skills.iter().any(|s| s.id == "boot-skill"));
    assert!(snap1.skills.iter().any(|s| s.id == "daily-notes"));
    assert!(snap1.skills.iter().any(|s| s.id == "hello"));
    assert!(
        snap1
            .mcp_servers
            .iter()
            .any(|s| s.name == "docs" && s.has_secret)
    );
    assert!(snap1.mcp_servers.iter().any(|s| {
        s.url == "https://plugin-docs.example/mcp"
            && s.owner == McpOwner::Plugin("sample-plugin".into())
    }));
    assert!(
        snap1
            .mcp_allowlist
            .iter()
            .any(|e| e.server_url == "https://mcp.example/mcp" && e.tool_name == "search_docs")
    );
    assert!(
        snap1
            .plugins
            .iter()
            .any(|p| p.name == "sample-plugin" && p.skill_count == 1 && p.mcp_count == 1)
    );
    write_sample_plugin(&plugin_dir, "sample-plugin", "1.3.0")?;
    bridge
        .install_plugin(&plugin_dir)
        .map_err(|e| e.to_string())?;
    // The name of an app does not make a server that the user added the app's.
    bridge
        .add_remote_mcp("notion", "https://notes.example/mcp", None)
        .map_err(|e| e.to_string())?;
    let named = rt.block_on(bridge.snapshot()).map_err(|e| e.to_string())?;
    assert!(
        named
            .mcp_servers
            .iter()
            .any(|s| s.id == "notion" && s.owner == McpOwner::User)
    );
    bridge
        .remove_remote_mcp("notion")
        .map_err(|e| e.to_string())?;
    drop(bridge);

    // Restart on the same root + FileSecrets: verify durable state survives!
    let (reopened, host_id_2) = open_bridge()?;
    assert_eq!(host_id_2, host_id_1);

    // Update model without retyping key keeps Stored key on same URL/protocol.
    reopened
        .save_provider(
            "openai-main",
            "openai-chat",
            "https://api.openai.com/v1",
            "gpt-4.1-mini",
            "",
        )
        .map_err(|e| e.to_string())?;

    let snap2 = rt
        .block_on(reopened.snapshot())
        .map_err(|e| e.to_string())?;
    assert!(
        snap2
            .supported_account_runtimes
            .iter()
            .any(|r| r == "demo-rt")
    );
    assert!(
        snap2
            .accounts
            .iter()
            .any(|a| a.id == managed.id && a.paused && a.display_name == "Primary Work")
    );
    assert!(snap2.providers.iter().any(|p| {
        p.name == "openai-main"
            && p.model == "gpt-4.1-mini"
            && p.key_state == ProviderKeyState::Stored
    }));
    assert!(snap2.skills.iter().any(|s| s.id == "boot-skill"));
    assert!(
        snap2
            .plugins
            .iter()
            .any(|p| p.name == "sample-plugin" && p.version == "1.3.0")
    );
    assert_eq!(
        snap2
            .plugins
            .iter()
            .filter(|p| p.name == "sample-plugin")
            .count(),
        1
    );
    assert!(
        !snap2
            .mcp_allowlist
            .iter()
            .any(|e| e.server_url == "https://plugin-docs.example/mcp")
    );
    assert!(
        snap2
            .mcp_servers
            .iter()
            .any(|s| s.name == "docs" && s.has_secret)
    );
    assert!(
        snap2
            .mcp_allowlist
            .iter()
            .any(|e| e.tool_name == "search_docs")
    );

    assert!(
        reopened
            .accounts()
            .resolve_for_launch("demo-rt", &managed.id)
            .is_err()
    );
    assert_eq!(
        reopened
            .accounts()
            .resolve_for_launch("demo-rt", &personal.id)
            .unwrap(),
        personal_home
    );
    reopened
        .set_account_paused("demo-rt", &managed.id, false)
        .map_err(|e| e.to_string())?;
    assert_eq!(
        reopened
            .accounts()
            .resolve_for_launch("demo-rt", &managed.id)
            .unwrap(),
        work_home
    );
    // Clean removals.
    reopened
        .delete_account("demo-rt", &managed.id)
        .map_err(|e| e.to_string())?;
    assert!(
        reopened
            .accounts()
            .resolve_for_launch("demo-rt", &managed.id)
            .is_err()
    );
    assert!(!work_home.exists());
    assert!(personal_home.is_dir());
    reopened
        .delete_account("demo-rt", &personal.id)
        .map_err(|e| e.to_string())?;
    assert!(
        reopened
            .remove_skill("daily-notes")
            .map_err(|e| e.to_string())?
    );
    assert!(
        reopened
            .remove_provider("openai-main")
            .map_err(|e| e.to_string())?
    );
    for extra in ["anthropic-main", "responses-main", "google-main"] {
        assert!(reopened.remove_provider(extra).map_err(|e| e.to_string())?);
    }
    assert!(
        reopened
            .revoke_mcp_tool("https://mcp.example/mcp", "search_docs")
            .map_err(|e| e.to_string())?
    );
    assert!(
        reopened
            .remove_remote_mcp("docs")
            .map_err(|e| e.to_string())?
    );
    assert!(
        reopened
            .remove_plugin("sample-plugin")
            .map_err(|e| e.to_string())?
    );
    let snap3 = rt
        .block_on(reopened.snapshot())
        .map_err(|e| e.to_string())?;
    assert!(snap3.accounts.iter().all(|a| a.is_default));
    assert!(snap3.providers.is_empty());
    assert!(snap3.plugins.is_empty());
    assert!(
        !snap3
            .skills
            .iter()
            .any(|s| s.id == "hello" || s.id == "daily-notes")
    );
    assert!(snap3.mcp_servers.is_empty());
    assert!(snap3.mcp_allowlist.is_empty());
    Ok(())
}

/// An MCP server on this computer with one tool, for whoever has the token.
struct McpServer {
    url: String,
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl McpServer {
    fn start(token: &str) -> Self {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (gone, bearer) = (stopped.clone(), format!("Bearer {token}"));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut length, mut allowed) = (0, false);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) < 3 {
                        break;
                    }
                    if let Some((name, value)) = line.trim().split_once(": ") {
                        match name.to_ascii_lowercase().as_str() {
                            "content-length" => length = value.parse().unwrap(),
                            "authorization" => allowed = value == bearer,
                            _ => {}
                        }
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let ask: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
                let result = match ask["method"].as_str() {
                    Some("initialize") => serde_json::json!({
                        "protocolVersion": ask["params"]["protocolVersion"],
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "docs", "version": "1"},
                    }),
                    _ => serde_json::json!({"tools": [{
                        "name": "search_docs",
                        "description": "Finds pages",
                        "inputSchema": {"type": "object"},
                    }]}),
                };
                let status = if gone.load(std::sync::atomic::Ordering::SeqCst) {
                    "503 Service Unavailable"
                } else if allowed {
                    "200 OK"
                } else {
                    "401 Unauthorized"
                };
                let answer =
                    serde_json::json!({"jsonrpc": "2.0", "id": ask["id"], "result": result})
                        .to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        Self { url, stopped }
    }

    fn stop(&self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn start_again(&self) {
        self.stopped
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn desktop_workbench_device_panels_end_to_end() -> Result<(), String> {
    let tmp = tempfile::TempDir::new().map_err(|e| e.to_string())?;
    let root = tmp.path().canonicalize().map_err(|e| e.to_string())?;
    let skill_dir = root.join("ui-skill");
    write_sample_skill(&skill_dir, "ui-skill", "UI pinned skill")?;
    let plugin_dir = root.join("ui-plugin");
    write_sample_plugin(&plugin_dir, "ui-plugin", "0.9.0")?;

    let mut app = desktop_engine(ColorScheme::Light, false);
    app.wait_for("id:desktop-shell")?;
    app.wait_for_within("Ready", Duration::from_secs(5))?;
    app.press("id:open-settings")?;
    app.wait_for("id:settings-page-general")?;
    app.press("id:theme-dark")?;
    app.press("id:theme-system")?;

    app.press("id:nav-tab-messaging")?;
    app.wait_for("id:messenger-panel")?;
    for tab in [
        "wechat", "feishu", "dingtalk", "wecom", "qq", "slack", "discord", "telegram",
    ] {
        app.wait_for(&format!("id:messaging-tab-{tab}"))?;
    }
    assert_eq!(
        app.screen().id("messaging-tab-imessage").is_ok(),
        cfg!(target_os = "macos")
    );
    for retired in [
        "messenger-platform",
        "messenger-bot",
        "messenger-post",
        "wechat-message",
        "messaging-bot",
    ] {
        assert!(app.screen().id(retired).is_err());
    }
    assert!(!app.screen().shows("Local chat"));
    app.press("id:messaging-tab-telegram")?;
    app.wait_for("id:messenger-bound >> text:Telegram")?;
    app.wait_for("id:messenger-connect")?;

    // Forwarding a Bot's replies is an automation, independent of account setup.
    app.press("id:nav-tab-automation")?;
    app.press("id:forward-tab-dingtalk")?;
    app.wait_for("id:messaging-enable")?;
    assert!(!app.screen().enabled("id:messaging-enable")?);
    app.type_text("id:messaging-account", "ding-app")?;
    app.type_text("id:messaging-secret", "ding-secret")?;
    app.type_text("id:messaging-address", "staff-1")?;
    assert!(app.screen().enabled("id:messaging-enable")?);
    app.press("id:forward-tab-feishu")?;
    app.wait_for("id:messaging-needs-account")?;
    assert!(app.screen().id("messaging-enable").is_err());
    // A look at another service loses nothing.
    app.press("id:forward-tab-dingtalk")?;
    app.wait_for("id:messaging-enable")?;
    assert!(app.screen().enabled("id:messaging-enable")?);
    app.press("id:forward-tab-feishu")?;
    app.press("id:messaging-connect-account")?;
    app.wait_for("id:connector-services")?;

    // Accounts: this computer itself is no account.
    app.press("id:nav-tab-accounts")?;
    app.wait_for("id:desktop-accounts-panel")?;
    assert!(!app.screen().shows("Personal Host"));

    // Models: the key is saved and never shown.
    app.press("id:nav-tab-providers")?;
    app.press("id:desktop-provider-add-btn")?;
    app.press("id:desktop-provider-custom-btn")?;
    assert!(!app.screen().enabled("id:desktop-provider-save-btn")?);
    app.type_text("id:desktop-provider-name-input", "openai-ui")?;
    app.type_text("id:desktop-provider-url-input", "https://api.openai.com/v1")?;
    app.type_text("id:desktop-provider-model-input", "gpt-4.1")?;
    app.type_text("id:desktop-provider-limit-input", "1024")?;
    app.type_text("id:desktop-provider-key-input", "sk-ui-secret-42")?;
    app.press("id:desktop-provider-save-btn")?;
    app.wait_for_within("openai-ui", Duration::from_secs(5))?;
    app.wait_for_within("Key saved", Duration::from_secs(5))?;
    app.wait_for("gpt-4.1 · api.openai.com · up to 1024 tokens")?;
    assert!(
        !app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("sk-ui-secret-42"))
    );

    // Another kind of service, with no key.
    app.press("id:desktop-provider-add-btn")?;
    app.press("id:desktop-provider-custom-btn")?;
    app.press("id:desktop-provider-protocol")?;
    app.press("Anthropic")?;
    app.type_text("id:desktop-provider-name-input", "anthropic-ui")?;
    app.type_text(
        "id:desktop-provider-url-input",
        "https://api.anthropic.com/v1",
    )?;
    app.type_text("id:desktop-provider-model-input", "claude-sonnet-4-5")?;
    app.press("id:desktop-provider-save-btn")?;
    app.wait_for_within("anthropic-ui", Duration::from_secs(5))?;
    app.wait_for_within(
        "claude-sonnet-4-5 · api.anthropic.com",
        Duration::from_secs(5),
    )?;
    app.wait_for("Needs a key")?;

    // Skills: a real local SKILL.md folder.
    app.press("id:nav-tab-skills")?;
    app.press("id:desktop-skill-add-btn")?;
    app.type_text(
        "id:desktop-skill-path-input",
        &skill_dir.display().to_string(),
    )?;
    app.type_text("id:desktop-skill-id-input", "ui-skill")?;
    app.press("id:desktop-skill-pin-btn")?;
    app.wait_for_within("UI pinned skill", Duration::from_secs(5))?;

    // Plugins: a real Agent Plugins 1.1.0 folder.
    app.press("id:nav-tab-plugins")?;
    app.press("id:desktop-plugin-add-btn")?;
    app.type_text(
        "id:desktop-plugin-path-input",
        &plugin_dir.display().to_string(),
    )?;
    app.press("id:desktop-plugin-install-btn")?;
    app.wait_for_within("ui-plugin", Duration::from_secs(5))?;
    let shown = app.screen().texts().join("\n");
    assert!(shown.contains("0.9.0"), "{shown}");

    // Tools: a server that wants a token says so, and shows what it has once it got one.
    let soon = Duration::from_secs(10);
    let server = McpServer::start("good-token");
    app.press("id:nav-tab-mcp")?;
    app.press("id:desktop-mcp-new-btn")?;
    app.type_text("id:desktop-mcp-name-input", "docs")?;
    app.type_text("id:desktop-mcp-url-input", &server.url)?;
    app.press("id:desktop-mcp-add-btn")?;
    app.wait_for_within("It needs a valid token or sign-in", soon)?;
    app.press("id:desktop-mcp-token-btn")?;
    app.type_text("id:desktop-mcp-new-token-input", "good-token")?;
    app.press("id:desktop-mcp-token-save-btn")?;
    // What was just added is open.
    app.wait_for_within("Finds pages", soon)?;
    app.press("id:desktop-mcp-allow-switch")?;
    app.press("id:nav-tab-abilities")?;
    app.wait_for_within("id:desktop-mcp-allowlist-entry", soon)?;
    app.wait_for("search_docs")?;
    assert!(!app.screen().shows("Boki asks before every step"));

    // While the server is away, what it may do can still be taken back.
    server.stop();
    app.press("id:nav-tab-mcp")?;
    app.press("label:More docs")?;
    app.press("id:desktop-mcp-check-btn")?;
    app.wait_for_within("Can’t reach it right now", soon)?;
    app.press("id:desktop-mcp-tools")?;
    app.wait_for("search_docs")?;
    app.press("id:desktop-mcp-allow-switch")?;
    app.wait_for_gone("search_docs", soon)?;

    // A name stands for one server.
    app.press("id:desktop-mcp-new-btn")?;
    app.type_text("id:desktop-mcp-name-input", "docs")?;
    app.type_text("id:desktop-mcp-url-input", "https://mcp.example/mcp")?;
    app.press("id:desktop-mcp-add-btn")?;
    app.wait_for_within("Another tool already has this name.", soon)?;
    app.press("id:dialog-cancel")?;

    // Removing asks first.
    app.on_dialog(|_| DialogAnswer::Press("Disconnect".into()));
    app.press("label:More docs")?;
    app.press("id:desktop-mcp-remove-btn")?;
    app.wait_for_gone("label:More docs", Duration::from_secs(5))?;

    // What was found out about it went with it: added again, it is asked again.
    server.start_again();
    app.press("id:desktop-mcp-new-btn")?;
    app.type_text("id:desktop-mcp-name-input", "docs")?;
    app.type_text("id:desktop-mcp-url-input", &server.url)?;
    app.type_text("id:desktop-mcp-token-input", "good-token")?;
    app.press("id:desktop-mcp-add-btn")?;
    app.wait_for_within("Finds pages", soon)?;

    // Whoever comes back to the page sees how things are now.
    server.stop();
    app.press("label:More docs")?;
    app.press("id:desktop-mcp-check-btn")?;
    app.wait_for_within("Can’t reach it right now", soon)?;
    server.start_again();
    app.press("id:nav-tab-abilities")?;
    app.press("id:nav-tab-mcp")?;
    app.wait_for_within("1 tool", soon)?;

    Ok(())
}

#[test]
fn desktop_accounts_interactive_login_and_quota_ui_flow() -> Result<(), String> {
    use boki_app::quota::{Answer, Quota, QuotaState, Scope, SignIn, Usage, Used, Window};
    use boki_app::store::{AccountLoginUiState, AccountRecord, DesktopTab, StoreBackend};
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct RecordedAccountEvents {
        starts: Vec<(String, Option<String>, Option<String>)>,
        codes: Vec<String>,
        cancels: usize,
        quotas: Vec<(String, Option<String>)>,
    }

    struct RecordingAccountBackend {
        store: BokiStore,
        events: Arc<Mutex<RecordedAccountEvents>>,
    }

    impl StoreBackend for RecordingAccountBackend {
        fn start_account_login(
            &self,
            runtime: &str,
            account_id: Option<&str>,
            label: Option<&str>,
        ) {
            self.events.lock().expect("events lock").starts.push((
                runtime.to_owned(),
                account_id.map(str::to_owned),
                label.map(str::to_owned),
            ));
            self.store.update(|s| {
                s.account_login = AccountLoginUiState::Running {
                    runtime: SharedString::from(runtime.to_owned()),
                    account_id: account_id.map(|id| SharedString::from(id.to_owned())),
                    url: Some("https://auth.demo.example/oauth/authorize?state=ui".into()),
                    user_code: Some("WXYZ-1234".into()),
                    needs_code: true,
                    code_submitted: false,
                };
            });
        }

        fn submit_account_login_code(&self, code: &str) {
            self.events
                .lock()
                .expect("events lock")
                .codes
                .push(code.to_owned());
            self.store.update(|s| {
                s.account_login = AccountLoginUiState::Completed {
                    runtime: "demo-rt".into(),
                    account_id: "acct-1".into(),
                    summary: "Signed in work@demo.example".into(),
                };
            });
        }

        fn cancel_account_login(&self) {
            self.events.lock().expect("events lock").cancels += 1;
            self.store
                .update(|s| s.account_login = AccountLoginUiState::Idle);
        }

        fn refresh_account_quota(&self, runtime: &str, account_id: Option<&str>) {
            self.events
                .lock()
                .expect("events lock")
                .quotas
                .push((runtime.to_owned(), account_id.map(str::to_owned)));
            let target_id = account_id.unwrap_or("default");
            self.store.update(|s| {
                if let Some(acct) = s
                    .accounts
                    .iter_mut()
                    .find(|a| a.runtime == runtime && a.id == target_id)
                {
                    acct.quota.last = Some(Quota {
                        runtime: runtime.to_owned(),
                        account: target_id.to_owned(),
                        sign_in: SignIn::In {
                            subscription: true,
                            who: None,
                        },
                        checked_at: 0,
                        answer: Answer::Told(Usage {
                            read_at: 0,
                            plan: Some("Pro".into()),
                            limited: false,
                            credits: None,
                            windows: vec![Window {
                                scope: Scope::NotStated,
                                label: "Current session".into(),
                                length_ms: None,
                                used: Used::of_ratio(0.42),
                                resets_at: None,
                            }],
                        }),
                    });
                }
            });
        }
    }

    static TEST_EVENTS: Mutex<Option<Arc<Mutex<RecordedAccountEvents>>>> = Mutex::new(None);
    let events = Arc::new(Mutex::new(RecordedAccountEvents::default()));
    *TEST_EVENTS.lock().expect("events slot") = Some(Arc::clone(&events));

    #[component]
    fn AccountsHarness() -> impl IntoElement {
        ensure_boki_theme();
        let initial = BokiState {
            desktop_tab: DesktopTab::Accounts,
            supported_account_runtimes: vec!["demo-rt".into()],
            accounts: vec![
                AccountRecord {
                    id: "default".into(),
                    runtime: "demo-rt".into(),
                    display_name: "demo-rt · System default".into(),
                    active: true,
                    paused: false,
                    verification_required: false,
                    look_again: false,
                    is_default: true,
                    host_state: "demo-rt · system default profile".into(),
                    supports_login: true,
                    supports_quota_probe: true,
                    quota: QuotaState::default(),
                },
                AccountRecord {
                    id: "acct-1".into(),
                    runtime: "demo-rt".into(),
                    display_name: "Work Team".into(),
                    active: false,
                    paused: false,
                    verification_required: true,
                    look_again: false,
                    is_default: false,
                    host_state: "demo-rt · work@demo.example".into(),
                    supports_login: true,
                    supports_quota_probe: true,
                    quota: QuotaState::default(),
                },
            ],
            ..BokiState::default()
        };
        let store = BokiStore::new_with_state(initial);
        if let Some(ev) = TEST_EVENTS.lock().expect("events slot").clone() {
            store.attach_backend(Rc::new(RecordingAccountBackend { store, events: ev }));
        }
        provide_context(store);
        nsh_core::element::desktop::window()
            .id("main")
            .content(move || {
                view()
                    .flex_1()
                    .bg(move || nsh_base::theme().background)
                    .child(boki_app::desktop::desktop_shell())
                    .child(
                        nsh_base::button()
                            .test_id("test-lock-drain")
                            .accessibility_label("Drain lock")
                            .on_press(move || {
                                store.set_maintenance_lock(MaintenanceLockState::Draining {
                                    reason: "updating".into(),
                                });
                            })
                            .child(text("Drain lock")),
                    )
            })
    }

    let mut app = Headless::start(EngineConfig {
        viewport: Size::new(Points(1280.0), Points(820.0)),
        environment: Environment {
            os: desktop_os(),
            color_scheme: ColorScheme::Light,
            ..Environment::default()
        },
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<AccountsHarness>())
    })
    .expect("start accounts harness");

    app.wait_for("Work Team")?;
    app.wait_for("Sign in again")?;

    // Check quota on managed account.
    app.press("label:More Work Team")?;
    app.press("id:desktop-account-quota-btn")?;
    app.wait_for("demo-rt · work@demo.example\nSubscription active · Plan: Pro")?;
    app.wait_for("Current session · scope not given")?;
    app.wait_for("42% used")?;

    // Start new login with label -> challenge URL + code rendered -> submit masked code without leaking.
    app.press("id:desktop-account-add-btn")?;
    app.type_text("id:desktop-account-new-label-input", "Second Team")?;
    app.press("id:desktop-account-start-login-btn")?;
    app.wait_for("id:desktop-account-login-active-card")?;
    app.wait_for("auth.demo.example")?;
    app.wait_for("WXYZ-1234")?;
    // Not a page Boki knows as a sign-in page, so it is copied and never opened from here.
    assert!(app.screen().id("desktop-account-login-open-btn").is_err());
    app.press("id:desktop-account-login-copy-url-btn")?;
    assert_eq!(
        app.screen().clipboard(),
        Some("https://auth.demo.example/oauth/authorize?state=ui")
    );

    app.type_text("id:desktop-account-login-code-input", "SECRET-UI-CODE-999")?;
    app.press("id:desktop-account-login-submit-code-btn")?;
    app.wait_for("id:desktop-account-login-completed")?;
    app.wait_for("Signed in work@demo.example")?;
    assert!(
        !app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("SECRET-UI-CODE-999")),
        "authorization code leaked into UI text"
    );

    // Dismiss completion banner.
    assert!(app.screen().id("desktop-account-login-completed").is_ok());
    app.press("id:desktop-account-login-dismiss-btn")?;
    assert!(app.screen().id("desktop-account-login-completed").is_err());

    // Re-authenticate opens active login card; Cancel sign-in resets it.
    app.press("id:desktop-account-reauth-btn")?;
    app.wait_for("id:desktop-account-login-active-card")?;
    assert!(app.screen().id("desktop-account-login-active-card").is_ok());
    app.press("id:desktop-account-login-cancel-btn")?;
    assert!(
        app.screen()
            .id("desktop-account-login-active-card")
            .is_err()
    );

    // MaintenanceLock::Draining blocks starting a new login.
    app.press("id:test-lock-drain")?;
    let starts_before = events.lock().expect("events lock").starts.len();
    assert!(!app.screen().enabled("id:desktop-account-add-btn")?);
    assert!(!app.screen().enabled("id:desktop-account-reauth-btn")?);
    let _ = app.press("id:desktop-account-reauth-btn");
    assert_eq!(
        events.lock().expect("events lock").starts.len(),
        starts_before
    );

    let recorded = events.lock().expect("events lock");
    assert_eq!(
        recorded.starts,
        vec![
            ("demo-rt".to_owned(), None, Some("Second Team".to_owned())),
            ("demo-rt".to_owned(), Some("acct-1".to_owned()), None),
        ]
    );
    assert_eq!(recorded.codes, vec!["SECRET-UI-CODE-999".to_owned()]);
    assert_eq!(
        recorded.quotas,
        vec![("demo-rt".to_owned(), Some("acct-1".to_owned()))]
    );
    assert!(recorded.cancels >= 2);
    Ok(())
}

/// Accounts whose usage stands differently, and what time does to the figures.
#[test]
fn desktop_accounts_tell_the_states_of_usage_apart() -> Result<(), String> {
    use boki_app::quota::{
        Answer, CheckFailure, Quota, QuotaState, Scope, SignIn, Usage, Used, Who, Window,
    };
    use boki_app::store::{AccountRecord, DesktopTab};
    const MINUTE: u64 = 60_000;
    const WEEK: u64 = 7 * 24 * 60 * MINUTE;

    fn week(scope: Scope, label: &str, percent: f64, resets_at: Option<u64>) -> Window {
        Window {
            scope,
            label: label.into(),
            length_ms: Some(WEEK),
            used: Used::of_ratio(percent / 100.0),
            resets_at,
        }
    }
    fn usage(windows: Vec<Window>) -> Usage {
        Usage {
            read_at: 0,
            plan: None,
            limited: false,
            credits: None,
            windows,
        }
    }
    fn account(name: &str, answer: Option<Answer>, checking: bool) -> AccountRecord {
        let last = answer.map(|answer| Quota {
            runtime: "claude".into(),
            account: name.to_owned(),
            sign_in: SignIn::Unknown,
            checked_at: 0,
            answer,
        });
        AccountRecord {
            id: name.to_owned().into(),
            runtime: "claude".into(),
            display_name: name.to_owned().into(),
            active: true,
            paused: false,
            verification_required: false,
            look_again: false,
            is_default: false,
            host_state: "claude · a@example.com".into(),
            supports_login: true,
            supports_quota_probe: true,
            quota: QuotaState {
                checking,
                last,
                dropped: name == "changed",
            },
        }
    }
    #[component]
    fn UsageHarness() -> impl IntoElement {
        ensure_boki_theme();
        let failed = |why, before| Some(Answer::Failed { why, before });
        let store = BokiStore::new_with_state(BokiState {
            desktop_tab: DesktopTab::Accounts,
            supported_account_runtimes: vec!["claude".into()],
            accounts: vec![
                account(
                    "told",
                    Some(Answer::Told(usage(vec![
                        week(Scope::Model("Opus".into()), "w", 88.0, Some(40 * MINUTE)),
                        week(Scope::NotStated, "OAuth apps", 12.0, None),
                    ]))),
                    false,
                ),
                account("never", None, false),
                account("changed", None, false),
                account("busy", None, true),
                account("out", Some(Answer::SignInNeeded), false),
                account("key", Some(Answer::NotOffered { by_sign_in: true }), false),
                account(
                    "silent",
                    Some(Answer::NotOffered { by_sign_in: false }),
                    false,
                ),
                account(
                    "taken",
                    Some(Answer::OtherPerson(Who {
                        email: "sam@example.com".into(),
                        organization: Some("Acme".into()),
                    })),
                    false,
                ),
                account("slow", failed(CheckFailure::TimedOut, None), false),
                account(
                    "stale",
                    failed(
                        CheckFailure::NoAnswer,
                        Some(usage(vec![week(Scope::Account, "w", 61.0, Some(WEEK))])),
                    ),
                    false,
                ),
            ],
            ..BokiState::default()
        });
        provide_context(store);
        nsh_core::element::desktop::window()
            .id("main")
            .content(|| view().flex_1().child(boki_app::desktop::desktop_shell()))
    }

    let mut app = Headless::start(EngineConfig {
        viewport: Size::new(Points(1280.0), Points(2000.0)),
        environment: Environment {
            os: desktop_os(),
            color_scheme: ColorScheme::Light,
            ..Environment::default()
        },
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<UsageHarness>())
    })
    .expect("start usage harness");
    app.wait_for("told")?;
    let count = |app: &Headless, words: &str| {
        let texts = app.screen().texts();
        texts.iter().filter(|text| text.contains(words)).count()
    };

    for words in [
        "1 week · Opus only",
        "OAuth apps · scope not given",
        "Reset time not given",
        "88% used",
        "Usage not checked yet",
        "Sign-in may have changed",
        "Checking usage…",
        "Sign in to see usage",
        "This sign-in doesn’t report usage",
        "Boki can’t read usage here",
        "Signed in as sam@example.com · Acme, not as this account. Sign in again.",
        "The usage check took too long",
        "These figures are from",
    ] {
        assert_eq!(count(&app, words), 1, "{words}");
    }
    // Only the account that has such a window shows one.
    assert_eq!(count(&app, "1 week · whole account"), 1);
    assert_eq!(count(&app, "61% used"), 1);
    assert_eq!(count(&app, ", may have changed"), 0);

    app.run_for(Duration::from_secs(31 * 60))?;
    assert_eq!(count(&app, ", may have changed"), 1);
    assert_eq!(count(&app, "88% used"), 1);

    app.run_for(Duration::from_secs(10 * 60))?;
    assert_eq!(count(&app, "88% used"), 0);
    assert_eq!(count(&app, "Check again"), 1);
    assert_eq!(count(&app, "61% used"), 1);
    Ok(())
}

/// The page is open, and a check comes back: somebody signed in outside of Boki, and has nothing left.
#[test]
fn desktop_accounts_show_an_answer_that_arrives_later() -> Result<(), String> {
    use boki_app::quota::{Answer, Quota, QuotaState, Scope, SignIn, Usage, Used, Window};
    use boki_app::store::{AccountRecord, DesktopTab, StoreBackend};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static LOOKS: AtomicUsize = AtomicUsize::new(0);
    const HOUR: u64 = 60 * 60_000;

    fn answer(now: u64) -> Quota {
        let window = |label: &str, used, resets_at| Window {
            scope: Scope::Account,
            label: label.into(),
            length_ms: None,
            used: Used::of_ratio(used),
            resets_at: Some(resets_at),
        };
        Quota {
            runtime: "claude".into(),
            account: "default".into(),
            sign_in: SignIn::In {
                subscription: true,
                who: None,
            },
            checked_at: now,
            answer: Answer::Told(Usage {
                read_at: now,
                plan: None,
                limited: true,
                credits: None,
                // One started anew after the page last looked at its clock.
                windows: vec![
                    window("long", 1.0, now + HOUR),
                    window("short", 0.3, now - 5_000),
                ],
            }),
        }
    }
    struct Backend(BokiStore);
    impl StoreBackend for Backend {
        fn refresh_account_quota(&self, _: &str, _: Option<&str>) {
            self.0.update(|s| {
                s.accounts[0].quota.last = Some(answer(nsh_core::time::unix_ms() as u64));
                s.accounts[0].verification_required = false;
                s.accounts[0].look_again = true;
            });
        }
        fn look_for_agents(&self) {
            LOOKS.fetch_add(1, Ordering::SeqCst);
        }
    }
    #[component]
    fn LateHarness() -> impl IntoElement {
        ensure_boki_theme();
        let store = BokiStore::new_with_state(BokiState {
            desktop_tab: DesktopTab::Accounts,
            supported_account_runtimes: vec!["claude".into()],
            accounts: vec![AccountRecord {
                id: "default".into(),
                runtime: "claude".into(),
                display_name: "claude".into(),
                active: false,
                paused: false,
                verification_required: true,
                look_again: false,
                is_default: true,
                host_state: "claude · system default profile".into(),
                supports_login: true,
                supports_quota_probe: true,
                quota: QuotaState::default(),
            }],
            ..BokiState::default()
        });
        store.attach_backend(Rc::new(Backend(store)));
        provide_context(store);
        nsh_core::element::desktop::window()
            .id("main")
            .content(|| view().flex_1().child(boki_app::desktop::desktop_shell()))
    }

    let mut app = Headless::start(EngineConfig {
        viewport: Size::new(Points(1280.0), Points(820.0)),
        environment: Environment {
            os: desktop_os(),
            color_scheme: ColorScheme::Light,
            ..Environment::default()
        },
        clock: Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)),
        ..EngineConfig::new(Root::of::<LateHarness>())
    })
    .expect("start late harness");
    app.wait_for("Usage not checked yet")?;
    app.run_for(Duration::from_secs(20))?;
    app.press("id:desktop-account-menu")?;
    app.press("id:desktop-account-default-quota-btn")?;
    app.wait_for("This account’s limit is used up.")?;
    let texts = app.screen().texts().join("\n");
    assert!(!texts.contains("may have changed"), "{texts}");
    assert_eq!(texts.matches("Check again").count(), 1, "{texts}");
    assert!(!texts.contains("30% used"), "{texts}");

    // The turns that wait do not go on by themselves, so the row names the way.
    assert!(!texts.contains("Sign in again"), "{texts}");
    assert!(
        texts.contains("Boki doesn’t use this sign-in yet."),
        "{texts}"
    );
    assert_eq!(LOOKS.load(Ordering::SeqCst), 0);
    app.press("id:desktop-account-look-btn")?;
    assert_eq!(LOOKS.load(Ordering::SeqCst), 1);
    Ok(())
}

/// The foot of the Code sidebar names the account that is nearest to the end of its week. Only the
/// button in it asks a service.
#[cfg(target_os = "macos")]
#[test]
fn the_foot_of_code_tells_the_week_of_whole_accounts() -> Result<(), String> {
    use boki_app::code::{CodeState, CodeStore, Link};
    use boki_app::quota::{Answer, Quota, QuotaState, Scope, SignIn, Usage, Used, Window};
    use boki_app::store::{AccountRecord, AgentState, LocalAgent, StoreBackend};
    use std::sync::Mutex;
    const MINUTE: u64 = 60_000;
    static ASKED: Mutex<Vec<(String, Option<String>)>> = Mutex::new(Vec::new());

    fn week(scope: Scope, percent: f64) -> Window {
        Window {
            scope,
            label: "w".into(),
            length_ms: Some(7 * 24 * 60 * MINUTE),
            used: Used::of_ratio(percent / 100.0),
            resets_at: Some(32 * MINUTE),
        }
    }
    fn told(read_at: u64, limited: bool, windows: Vec<Window>) -> QuotaState {
        QuotaState {
            last: Some(Quota {
                runtime: "claude".into(),
                account: "default".into(),
                sign_in: SignIn::Unknown,
                checked_at: read_at,
                answer: Answer::Told(Usage {
                    read_at,
                    plan: None,
                    limited,
                    credits: None,
                    windows,
                }),
            }),
            ..QuotaState::default()
        }
    }
    fn account(runtime: &str, name: Option<&str>, quota: QuotaState) -> AccountRecord {
        AccountRecord {
            id: name.unwrap_or("default").to_owned().into(),
            runtime: runtime.to_owned().into(),
            display_name: name.unwrap_or(runtime).to_owned().into(),
            active: true,
            paused: false,
            verification_required: false,
            look_again: false,
            is_default: name.is_none(),
            host_state: runtime.to_owned().into(),
            supports_login: true,
            supports_quota_probe: true,
            quota,
        }
    }
    struct Backend(BokiStore);
    impl StoreBackend for Backend {
        fn refresh_account_quota(&self, runtime: &str, account: Option<&str>) {
            let asked = (runtime.to_owned(), account.map(str::to_owned));
            ASKED.lock().unwrap().push(asked);
            let now = nsh_core::time::unix_ms() as u64;
            let quota = if account.is_some() {
                // The five hours are used up, though much of the week is left.
                let mut hours = week(Scope::Account, 100.0);
                hours.length_ms = Some(5 * 60 * MINUTE);
                let mut windows = vec![hours, week(Scope::Account, 20.0)];
                for window in &mut windows {
                    window.resets_at = Some(now + 60 * MINUTE);
                }
                told(now, true, windows)
            } else {
                // Somebody else has signed in there.
                QuotaState {
                    dropped: true,
                    ..QuotaState::default()
                }
            };
            self.0.update(|s| {
                let mut accounts = s.accounts.iter_mut();
                let asked = accounts.find(|a| {
                    a.runtime == runtime && account.map_or(a.is_default, |id| a.id == id)
                });
                asked.expect("an account it lists").quota = quota;
            });
        }
    }
    #[component]
    fn FootHarness() -> impl IntoElement {
        ensure_boki_theme();
        let mut paused = account(
            "codex",
            Some("Resting"),
            told(0, false, vec![week(Scope::Account, 95.0)]),
        );
        paused.paused = true;
        // Its program was removed, the account stays.
        let gone = account(
            "gemini",
            Some("Gone"),
            told(0, false, vec![week(Scope::Account, 96.0)]),
        );
        let mut no_length = week(Scope::Account, 98.0);
        no_length.length_ms = None;
        let here = |id: &str| LocalAgent {
            id: id.into(),
            version: None,
            state: AgentState::Ready,
            subscribed: true,
            never_asks: false,
            can_only_read: true,
            effort: false,
            allowed: false,
            can_resume: false,
            models: Vec::new(),
        };
        let claude = vec![
            week(Scope::Model("Opus".into()), 88.0),
            week(Scope::Account, 61.0),
        ];
        let store = BokiStore::new_with_state(BokiState {
            desktop_tab: DesktopTab::Code,
            agents: vec![here("claude"), here("codex")],
            accounts: vec![
                account(
                    "codex",
                    None,
                    told(0, false, vec![week(Scope::Account, 40.0)]),
                ),
                account("claude", None, told(0, false, claude)),
                account(
                    "codex",
                    Some("Work"),
                    told(
                        0,
                        false,
                        vec![
                            week(Scope::Model("Mini".into()), 99.0),
                            week(Scope::NotStated, 97.0),
                            no_length,
                        ],
                    ),
                ),
                paused,
                gone,
            ],
            ..BokiState::default()
        });
        store.attach_backend(std::rc::Rc::new(Backend(store)));
        provide_context(store);
        provide_context(CodeStore::new(CodeState {
            link: Link::Ready,
            ..CodeState::default()
        }));
        nsh_core::element::desktop::window()
            .id("main")
            .content(|| view().flex_1().child(boki_app::desktop::desktop_shell()))
    }

    let mut app = Headless::start(EngineConfig {
        viewport: Size::new(Points(840.0), Points(560.0)),
        environment: Environment {
            os: Os::MacOs,
            color_scheme: ColorScheme::Light,
            ..Environment::default()
        },
        // The figures are from the start of the clock.
        clock: Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(29 * 60)),
        ..EngineConfig::new(Root::of::<FootHarness>())
    })
    .expect("start foot harness");
    let has = |app: &Headless, words: &str| {
        let texts = app.screen().texts();
        texts.iter().any(|text| text.contains(words))
    };
    app.wait_for("61% of week used")?;
    assert!(has(&app, "Claude"));

    app.press("id:code-usage")?;
    app.wait_for("1 week · Opus only")?;
    assert!(has(&app, "Work · Codex"));
    assert!(!has(&app, "Resting") && !has(&app, "Gone"));
    app.press("id:code-usage")?;
    app.wait_until("closed", Duration::from_secs(5), |screen| {
        screen.id("code-usage-all").is_err()
    })?;

    app.run_for(Duration::from_secs(90))?;
    assert!(has(&app, "Was 61% of week used"));
    // The week began anew, and what was used of the last one says nothing.
    app.run_for(Duration::from_secs(2 * 60))?;
    assert!(has(&app, "No weekly figure") && !has(&app, "61%"));
    assert!(ASKED.lock().unwrap().is_empty());

    app.press("id:code-usage")?;
    app.press("id:code-usage-check")?;
    app.wait_for("Sign-in may have changed. Check usage again.")?;
    app.wait_for("Limit used up")?;
    assert_eq!(
        *ASKED.lock().unwrap(),
        [
            ("codex".to_owned(), None),
            ("claude".to_owned(), None),
            ("codex".to_owned(), Some("Work".to_owned())),
        ]
    );

    app.press("id:code-usage-accounts")?;
    app.wait_for("id:desktop-account-card")?;
    assert!(app.screen().id("code-usage").is_err());
    Ok(())
}

#[test]
fn desktop_voice_edits_only_current_draft() -> Result<(), String> {
    use nsh_extra::speech::{self, SpeechBackend, SpeechControl, SpeechRequest, SpeechSink};
    #[derive(Default)]
    struct Dictation(std::sync::Mutex<Option<SpeechSink>>);
    struct Listening(SpeechSink);
    impl SpeechControl for Listening {
        fn stop(&mut self) {
            self.0.result("two words", true);
            self.0.end(None);
        }
        fn abort(&mut self) {}
    }
    impl SpeechBackend for Dictation {
        fn start(&self, _: SpeechRequest, sink: SpeechSink) -> Box<dyn SpeechControl> {
            self.0.lock().unwrap().replace(sink.clone());
            sink.start();
            sink.result("one", false);
            Box::new(Listening(sink))
        }
    }
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            speech::set_backend(None)
        }
    }
    let _restore = Restore;
    let backend = std::sync::Arc::new(Dictation::default());
    speech::set_backend(Some(backend.clone()));
    let mut app = desktop_engine(ColorScheme::Light, true);
    app.wait_for("Ready")?;
    app.wait_for("id:conv-voice-start")?;
    app.type_text("id:desktop-composer-input", "Draft")?;
    app.press("id:conv-voice-start")?;
    app.wait_for("id:conv-voice-done")?;
    app.run_for(Duration::from_millis(50))?;
    assert_eq!(
        app.screen().input_text("id:desktop-composer-input")?,
        Some("Draft one")
    );
    app.press("id:conv-voice-cancel")?;
    assert_eq!(
        app.screen().input_text("id:desktop-composer-input")?,
        Some("Draft")
    );
    app.press("id:conv-voice-start")?;
    app.wait_for("id:conv-voice-done")?;
    app.press("id:conv-voice-done")?;
    app.wait_for("id:conv-voice-start")?;
    assert_eq!(
        app.screen().input_text("id:desktop-composer-input")?,
        Some("Draft two words")
    );
    app.press("id:conv-voice-start")?;
    app.wait_for("id:conv-voice-done")?;
    app.run_for(Duration::from_millis(50))?;
    app.press_window_close("main")?;
    assert!(
        !backend
            .0
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .result("late", true)
    );
    app.reopen()?;
    app.wait_for("id:conv-voice-start")?;
    assert_eq!(
        app.screen().input_text("id:desktop-composer-input")?,
        Some("Draft two words one")
    );
    assert!(app.screen().enabled("id:desktop-send-btn")?);
    Ok(())
}

#[test]
fn desktop_accepts_model_suggestion_after_receipt() -> Result<(), String> {
    #[component]
    fn SuggestionHarness() -> impl IntoElement {
        use boki_app::store::{MessageItem, MessageKey};
        ensure_boki_theme();
        let mut initial = BokiState {
            active_thread_id: "thread-main".into(),
            threads: vec![test_thread(
                "thread-main",
                ThreadKind::Main,
                ThreadStatus::Idle,
            )],
            tray_ready: true,
            ..BokiState::default()
        };
        let (request_key, _) = initial
            .send_owner_message("thread-main", "Review", 1, false)
            .unwrap();
        initial.apply_receipt(HostReceipt {
            request_key,
            reply: ReceiptReply::Turn(TurnId::new("answer")),
        });
        let mut items = initial.messages.to_vec();
        items.push(MessageItem {
            key: MessageKey::new("reply"),
            thread_id: "thread-main".into(),
            request_key: None,
            turn_id: Some(TurnId::new("answer")),
            author: MessageAuthor::Assistant,
            text: "Ready.\n<!-- next: Check the totals -->".into(),
            delivery_note: None,
            entry_animated: false,
            coalesced: false,
        });
        initial.messages = items.into();
        let store = BokiStore::new_with_state(initial);
        provide_context(store);
        nsh_core::element::desktop::window()
            .id("main")
            .content(move || {
                view()
                    .flex_1()
                    .child(boki_app::desktop::desktop_shell())
                    .child(
                        nsh_base::button()
                            .test_id("replace-reply")
                            .child(text("Replace"))
                            .on_press(move || {
                                store.update(|s| {
                                    let mut rows = s.messages.to_vec();
                                    let item = rows.last_mut().unwrap();
                                    item.key = MessageKey::new("replacement");
                                    item.text = "Latest reply.".into();
                                    s.messages = rows.into();
                                })
                            }),
                    )
            })
    }
    let mut app = Headless::start(EngineConfig {
        viewport: Size::new(Points(1280.), Points(820.)),
        environment: Environment {
            os: desktop_os(),
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<SuggestionHarness>())
    })
    .map_err(|e| e.to_string())?;
    app.wait_for("id:accept-next-prompt")?;
    app.press("id:accept-next-prompt")?;
    assert_eq!(
        app.screen().input_text("id:desktop-composer-input")?,
        Some("Check the totals")
    );
    assert!(app.screen().enabled("id:desktop-send-btn")?);
    app.press("id:message-copy")?;
    assert_eq!(app.screen().clipboard(), Some("Ready."));
    app.press("id:replace-reply")?;
    app.wait_for("text:Latest reply.")?;
    app.press("id:message-copy")?;
    assert_eq!(app.screen().clipboard(), Some("Latest reply."));
    app.press("id:report-from-reply")?;
    app.wait_for("id:report-editor")?;
    assert!(!app.shows("Ready."));
    Ok(())
}

/// What the window asked for. The app under test runs on a thread of its own.
static ASKED: std::sync::Mutex<Vec<boki_app::board::BoardAction>> =
    std::sync::Mutex::new(Vec::new());
struct BoardActions;
impl boki_app::store::StoreBackend for BoardActions {
    fn board_action(&self, action: boki_app::board::BoardAction) {
        ASKED.lock().unwrap().push(action);
    }
}

/// One bot with a plugin it may use, and a report of its own without a table.
fn bot_with_a_plugin() -> BokiState {
    use boki_app::board::{Agent, Board};
    let mut state = chat_state();
    state.pending_approvals.clear();
    state.providers = vec![boki_app::store::ProviderRecord {
        profile_hash: "fixture-fast".into(),
        id: "Fast".into(),
        name: "Fast".into(),
        protocol: "openai-chat".into(),
        base_url: "https://models.example/v1".into(),
        model: "small".into(),
        key_state: boki_app::store::ProviderKeyState::Stored,
        enabled: true,
        answer_limit: None,
    }];
    let agent = |id: &str, never_asks: bool| boki_app::store::LocalAgent {
        id: id.into(),
        version: None,
        state: boki_app::store::AgentState::Ready,
        subscribed: !never_asks,
        never_asks,
        can_only_read: !never_asks,
        effort: false,
        allowed: never_asks,
        can_resume: true,
        models: Vec::new(),
    };
    let codex = boki_app::store::LocalAgent {
        models: vec![boki_app::store::AgentModel {
            id: "m-large".into(),
            name: "M Large".into(),
            efforts: vec!["low".into(), "high".into(), "ultra".into()],
            default_effort: Some("high".into()),
            is_default: true,
        }],
        effort: true,
        ..agent("codex", false)
    };
    state.agents = vec![agent("claude", false), agent("opencode", true), codex];
    let url = "https://tables.example/mcp".to_owned();
    let mut board = Board {
        agents: vec![Agent {
            id: "boki".into(),
            name: "Boki".into(),
            main: "thread-main".into(),
            standing: byok_bot_collaboration::rules::Standing::Active,
            mode: byok_bot_collaboration::rules::Mode::Auto,
            instructions: String::new(),
        }],
        ..Board::default()
    };
    board.automation.tools.insert(
        "boki".into(),
        [("tables".to_owned(), url.clone())].into_iter().collect(),
    );
    board.reports.plugin_tools = vec![boki_app::board::reports::plugin::Target {
        plugin: "Sheets".into(),
        digest: "d".into(),
        server: "tables".into(),
        url,
        tool: "totals".into(),
    }];
    board.reports.items = vec![std::sync::Arc::new(boki_app::board::reports::Report {
        layout: None,
        id: "plan".into(),
        bot: "boki".into(),
        thread: "thread-main".into(),
        origin: None,
        rev: 1,
        draft: boki_app::board::reports::Draft {
            title: "Plan".into(),
            markdown: "What we know so far.".into(),
            ..Default::default()
        },
    })];
    state.board = board;
    state
}

#[test]
fn a_bot_has_models_for_its_other_work_and_reports_take_plugin_data() -> Result<(), String> {
    use boki_app::board::reports::Change;
    use boki_app::board::{BoardAction, Control};
    #[component]
    fn PluginHarness() -> impl IntoElement {
        ensure_boki_theme();
        let store = BokiStore::new_with_state(bot_with_a_plugin());
        store.attach_backend(std::rc::Rc::new(BoardActions));
        provide_context(store);
        harness_window(move || {
            view()
                .flex_1()
                .child(boki_app::desktop::desktop_shell())
                .child(
                    nsh_base::button()
                        .test_id("answered")
                        .child(text("answered"))
                        .on_press(move || store.update(|s| s.board_busy = false)),
                )
                .child(
                    nsh_base::button()
                        .test_id("unlisted")
                        .child(text("unlisted"))
                        .on_press(move || {
                            store.update(|s| {
                                let models = &mut s.board.automation.models;
                                models.insert("boki".into(), "agent:claude:m-unlisted".into());
                            });
                        }),
                )
                .into_element()
        })
    }
    let mut app = start_harness::<PluginHarness>(desktop_os(), 1280.0);
    app.wait_for("id:bot-model")?;
    app.press("id:thread-menu")?;
    app.press("id:bot-memory")?;
    app.wait_for("id:boki-scene-search")?;
    app.press("id:profile-close")?;
    app.wait_for_gone("id:boki-scene-search", Duration::from_secs(1))?;
    app.press("id:bot-model")?;
    app.press("text:Change agent…")?;
    app.wait_for("id:profile-model")?;
    app.press("id:profile-model")?;
    app.press("text:Claude")?;
    assert_eq!(
        ASKED.lock().unwrap().pop(),
        Some(BoardAction::Manage(Control::Model {
            bot: "boki".into(),
            provider: Some("agent:claude".into()),
        }))
    );
    app.press("id:answered")?;
    app.press("id:profile-model")?;
    app.press("text:OpenCode")?;
    assert_eq!(
        ASKED.lock().unwrap().pop(),
        Some(BoardAction::Manage(Control::Model {
            bot: "boki".into(),
            provider: Some("agent:opencode".into()),
        }))
    );
    app.press("id:answered")?;
    app.press("id:unlisted")?;
    app.wait_for("text:m-unlisted")?;
    app.press("id:profile-model")?;
    app.press("id:bot-agent-claude")?;
    app.wait_for("text:m-unlisted >> nth=1")?;
    app.press("id:bot-agent-codex")?;
    app.press("text:M Large")?;
    assert_eq!(
        ASKED.lock().unwrap().pop(),
        Some(BoardAction::Manage(Control::Model {
            bot: "boki".into(),
            provider: Some("agent:codex:m-large".into()),
        }))
    );
    app.press("id:answered")?;
    app.press("id:profile-model")?;
    app.press("id:bot-task-executor")?;
    app.press("id:bot-agent-codex >> nth=1")?;
    app.press("text:M Large")?;
    assert_eq!(
        ASKED.lock().unwrap().pop(),
        Some(BoardAction::Manage(Control::TaskModel {
            bot: "boki".into(),
            provider: Some("agent:codex:m-large".into()),
        }))
    );
    app.press("id:answered")?;
    app.press("id:profile-model")?;
    app.press("id:bot-task-executor")?;
    app.press("text:OpenCode >> nth=1")?;
    assert_eq!(
        ASKED.lock().unwrap().pop(),
        Some(BoardAction::Manage(Control::TaskModel {
            bot: "boki".into(),
            provider: Some("agent:opencode".into()),
        }))
    );
    app.press("id:answered")?;
    app.press("id:profile-model")?;
    app.press("id:bot-model-tasks")?;
    app.wait_for("text:Same model")?;
    app.press("text:Fast · small >> nth=1")?;
    assert_eq!(
        ASKED.lock().unwrap().pop(),
        Some(BoardAction::Manage(Control::SpecialistModel {
            bot: "boki".into(),
            provider: Some("Fast".into()),
        }))
    );
    app.press("id:answered")?;
    app.press("id:profile-model")?;
    app.press("id:bot-model-summaries")?;
    app.press("text:Fast · small · brief")?;
    assert_eq!(
        ASKED.lock().unwrap().pop(),
        Some(BoardAction::Manage(Control::LeadModel {
            bot: "boki".into(),
            choice: Some(boki_app::board::LeadModel {
                provider: "Fast".into(),
                low_effort: true,
            }),
        }))
    );
    app.press("id:answered")?;

    app.press("id:report-library")?;
    app.press("id:report-item")?;
    app.press("id:report-add-source")?;
    app.press("text:Sheets · totals")?;
    app.press("id:report-source-options")?;
    app.type_text("id:report-plugin-arguments", "{\"year\": 2026")?;
    app.wait_for("text:Boki can’t read what to ask for. Check the quotes and brackets.")?;
    assert!(!app.screen().enabled("id:report-source-run")?);
    app.type_text("id:report-plugin-arguments", "}")?;
    app.type_text("id:report-plugin-pointer", "/tables/0")?;
    app.press("id:report-source-run")?;
    let Some(BoardAction::Report(change)) = ASKED.lock().unwrap().pop() else {
        return Err("the report asked for no data".into());
    };
    let Change::AttachPlugin { id, base, request } = *change else {
        return Err("not a request for plugin data".into());
    };
    assert_eq!((id.as_str(), base), ("plan", 1));
    assert_eq!(request.input["year"], 2026);
    assert_eq!(request.pointer.as_deref(), Some("/tables/0"));
    Ok(())
}

#[test]
fn a_chat_offers_the_models_of_its_agent_and_how_long_they_think() -> Result<(), String> {
    use boki_app::board::{BoardAction, Control, Effort};
    static CHOSEN: std::sync::Mutex<Vec<BoardAction>> = std::sync::Mutex::new(Vec::new());
    struct Choices;
    impl boki_app::store::StoreBackend for Choices {
        fn board_action(&self, action: BoardAction) {
            CHOSEN.lock().unwrap().push(action);
        }
    }
    #[component]
    fn ChoiceHarness() -> impl IntoElement {
        ensure_boki_theme();
        let mut state = bot_with_a_plugin();
        let models = &mut state.board.automation.models;
        models.insert("boki".into(), "agent:codex".into());
        let store = BokiStore::new_with_state(state);
        store.attach_backend(std::rc::Rc::new(Choices));
        provide_context(store);
        let answer = move |id: &'static str, provider: &'static str| {
            nsh_base::button()
                .test_id(id)
                .child(text(id))
                .on_press(move || {
                    store.update(|s| {
                        s.board_busy = false;
                        let automation = &mut s.board.automation;
                        automation.models.insert("boki".into(), provider.into());
                        let effort = Effort {
                            provider: "agent:codex".into(),
                            level: "ultra".into(),
                        };
                        automation.efforts.insert("boki".into(), effort);
                    });
                })
        };
        harness_window(move || {
            view()
                .flex_1()
                .child(boki_app::desktop::desktop_shell())
                .child(answer("thinks", "agent:codex"))
                .child(answer("moves", "Fast"))
                .into_element()
        })
    }
    let mut app = start_harness::<ChoiceHarness>(desktop_os(), 1280.0);
    app.wait_for("id:bot-model")?;
    app.press("id:bot-model")?;
    app.wait_for("text:M Large")?;
    for elsewhere in ["OpenCode", "Claude", "Fast · small", "Task executor"] {
        assert!(!app.shows(elsewhere), "{elsewhere}");
    }
    app.wait_for("text:Effort · Default (High)")?;
    app.press("id:bot-effort")?;
    app.wait_for("text:Low")?;
    app.press("text:ultra")?;
    assert_eq!(
        CHOSEN.lock().unwrap().pop(),
        Some(BoardAction::Manage(Control::Effort {
            bot: "boki".into(),
            choice: Some(Effort {
                provider: "agent:codex".into(),
                level: "ultra".into(),
            }),
        }))
    );
    app.press("id:thinks")?;
    app.wait_for("text:Codex · ultra")?;

    // A model with a key says nothing of its levels, and the choice for another one is not its own.
    app.press("id:moves")?;
    app.wait_for_gone("text:Codex · ultra", Duration::from_secs(1))?;
    app.press("id:bot-model")?;
    app.wait_for("text:Fast · small")?;
    assert!(!app.shows("M Large") && app.screen().id("bot-effort").is_err());
    Ok(())
}

/// What the owner did with a bot, and what was sent to it, one line each.
static DONE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Answers like the Host, but only when a test says so.
struct BesideActions;
impl boki_app::store::StoreBackend for BesideActions {
    fn board_action(&self, action: boki_app::board::BoardAction) {
        DONE.lock().unwrap().push(format!("{action:?}"));
    }
    fn read_memory(&self, bot: String, query: String) {
        DONE.lock().unwrap().push(format!("read {bot} {query:?}"));
    }
}

#[test]
fn a_bot_is_changed_beside_its_chat_and_a_switch_keeps_what_is_being_written() -> Result<(), String>
{
    use boki_app::board::{BoardAction, Control};
    #[component]
    fn ProfileHarness() -> impl IntoElement {
        ensure_boki_theme();
        let mut state = bot_with_a_plugin();
        state.board.agents[0].instructions = "Watch the news.".into();
        state.board.agents[0].standing = byok_bot_collaboration::rules::Standing::Suspended;
        state.mcp_servers = vec![boki_app::store::McpServerRecord {
            id: "docs".into(),
            name: "Team docs".into(),
            url: "https://docs.example/mcp".into(),
            owner: Default::default(),
            auth_summary: "bearer".into(),
            has_secret: false,
            enabled: true,
            always_allow_desktop_only: false,
            transport_note: SharedString::default(),
        }];
        let store = BokiStore::new_with_state(state);
        store.attach_backend(std::rc::Rc::new(BesideActions));
        provide_context(store);
        harness_window(move || {
            view()
                .flex_1()
                .child(boki_app::desktop::desktop_shell())
                .child(
                    nsh_base::button()
                        .test_id("given")
                        .child(text("given"))
                        .on_press(move || {
                            store.update(|s| {
                                let tools = s.board.automation.tools.get_mut("boki").unwrap();
                                tools.insert("docs".into(), "https://docs.example/mcp".into());
                                s.board_busy = false;
                                s.board_reply = Some(Ok("boki".into()));
                            });
                        }),
                )
                .child(
                    nsh_base::button()
                        .test_id("remembered")
                        .child(text("remembered"))
                        .on_press(move || {
                            store.update(|s| {
                                let view = s.memory_view.as_mut().unwrap();
                                view.result = Some(Ok(vec![
                                    ("MEMORY.md".into(), "Likes short answers.".into()),
                                    ("notes/trips/lisbon.md".into(), "Hotel in Alfama.".into()),
                                ]));
                            });
                        }),
                )
                .into_element()
        })
    }
    let last = || DONE.lock().unwrap().pop();
    let mut app = start_harness::<ProfileHarness>(desktop_os(), 1280.0);
    app.wait_for("id:thread-menu")?;
    app.press("id:thread-menu")?;
    app.press("id:bot-edit")?;
    app.wait_for("id:bot-profile")?;
    assert_eq!(
        app.screen().input_text("id:profile-instructions")?,
        Some("Watch the news.")
    );
    assert!(app.screen().id("profile-save").is_err());
    app.type_text("id:profile-instructions", " Keep it short.")?;
    app.wait_for("id:profile-save")?;

    app.press("id:profile-tab-tools")?;
    app.wait_for("text:Team docs")?;
    // The bot was given `tables`, which is not there any more.
    app.wait_for("text:Can’t be found any more")?;
    app.press("id:profile-tool-switch >> nth=0")?;
    let given = BoardAction::Manage(Control::Tool {
        bot: "boki".into(),
        id: "docs".into(),
        url: "https://docs.example/mcp".into(),
        attach: true,
    });
    assert_eq!(last(), Some(format!("{given:?}")));
    app.press("id:given")?;

    app.press("id:profile-tab-persona")?;
    app.press("id:profile-save")?;
    let saved = BoardAction::Bot {
        id: "boki".into(),
        name: "Boki".into(),
        instructions: "Watch the news. Keep it short.".into(),
        edit: true,
    };
    assert_eq!(last(), Some(format!("{saved:?}")));

    app.press("id:profile-tab-memory")?;
    app.wait_for("id:boki-scene-search")?;
    assert_eq!(last().as_deref(), Some("read boki \"\""));
    app.press("id:remembered")?;
    app.wait_for("text:Likes short answers.")?;
    assert!(!app.shows("Hotel in Alfama."));
    app.press("text:lisbon")?;
    app.wait_for("text:Hotel in Alfama.")?;

    // One thing stands beside the chat at a time.
    app.press("id:report-library")?;
    app.wait_for_gone("id:bot-profile", Duration::from_secs(1))?;
    app.press("id:composer-plus")?;
    app.press("id:composer-tools")?;
    app.wait_for("text:Team docs")?;
    app.press("id:profile-close")?;
    app.wait_for_gone("id:bot-profile", Duration::from_secs(1))?;
    Ok(())
}

/// The files a bot was given, and the messages it got.
static SENT: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Has no room for a file at first.
struct FileActions(std::cell::Cell<bool>);
impl boki_app::store::StoreBackend for FileActions {
    fn keep_files(
        &self,
        thread: String,
        files: Vec<std::path::PathBuf>,
        kept: boki_app::store::KeptFiles,
    ) {
        assert_eq!(thread, "thread-main");
        let names = files
            .iter()
            .map(|f| f.file_name().unwrap().to_str().unwrap());
        let _ = kept.send(if self.0.replace(true) {
            Ok(names.map(|n| format!("files/{n}")).collect())
        } else {
            Err("A file can have 100 MB at most.".into())
        });
    }
    fn send_owner_message(
        &self,
        _thread: &str,
        body: &str,
        _now_ms: u64,
        _from_mobile: bool,
    ) -> Result<(RequestKey, MessageKey), SharedString> {
        SENT.lock().unwrap().push(body.to_owned());
        Ok((RequestKey::new("request"), MessageKey::new("message")))
    }
}

#[test]
fn files_go_along_with_a_message_and_stay_when_they_cannot() -> Result<(), String> {
    #[component]
    fn FilesHarness() -> impl IntoElement {
        ensure_boki_theme();
        let store = BokiStore::new_with_state(bot_with_a_plugin());
        store.attach_backend(std::rc::Rc::new(FileActions(false.into())));
        provide_context(store);
        harness_window(|| {
            view()
                .flex_1()
                .child(boki_app::desktop::desktop_shell())
                .child(nsh_design::toaster())
                .into_element()
        })
    }
    let mut app = start_harness::<FilesHarness>(desktop_os(), 1280.0);
    app.wait_for("id:composer-plus")?;
    assert!(!app.screen().enabled("id:desktop-send-btn")?);
    app.on_open_dialog(vec!["/desk/plan.md".into(), "/desk/photo.png".into()])?;
    app.press("id:composer-plus")?;
    app.press("id:composer-attach")?;
    app.wait_for("text:plan.md")?;
    app.wait_for("text:photo.png")?;
    app.press("id:composer-file-remove >> nth=1")?;
    app.wait_for_gone("text:photo.png", Duration::from_secs(1))?;
    app.type_text("id:desktop-composer-input", "Read this")?;

    app.press("id:desktop-send-btn")?;
    app.wait_for("text:A file can have 100 MB at most.")?;
    app.wait_for("text:plan.md")?;
    assert!(SENT.lock().unwrap().is_empty());

    app.type_text("id:desktop-composer-input", "!")?;
    app.press_key("Enter")?;
    app.wait_for_gone("id:composer-files", Duration::from_secs(1))?;
    assert_eq!(
        *SENT.lock().unwrap(),
        ["Read this!\n\nFiles: files/plan.md"]
    );
    assert_eq!(
        app.screen().input_text("id:desktop-composer-input")?,
        Some("")
    );
    // The model stands at the right, by the button that sends.
    let left = |id: &str| -> Result<Points, String> {
        Ok(app
            .screen()
            .layout(id)?
            .ok_or("not laid out")?
            .bounds
            .origin
            .x)
    };
    assert!(left("id:composer-plus")? < left("id:bot-model")?);
    let gap = left("id:desktop-send-btn")? - left("id:bot-model")?;
    assert!(gap.0 < 260.0, "{gap:?}");
    Ok(())
}

#[test]
fn the_bars_over_the_chat_and_the_pane_beside_it_stand_on_one_line() -> Result<(), String> {
    #[component]
    fn PanesHarness() -> impl IntoElement {
        ensure_boki_theme();
        provide_context(BokiStore::new_with_state(chat_state()));
        harness_window(|| boki_app::desktop::desktop_shell().into_element())
    }

    let mut app = start_harness::<PanesHarness>(Os::MacOs, 1280.0);
    app.wait_for("id:report-library")?;
    app.press("id:report-library")?;
    app.wait_for("id:reports-bar")?;
    let middle = |id: &str| -> Result<Points, String> {
        let at = app.screen().layout(id)?.ok_or("not laid out")?.bounds;
        Ok(at.origin.y + at.size.height / 2.0)
    };
    assert_eq!(middle("id:conv-header")?, middle("id:reports-bar")?);
    Ok(())
}

#[test]
fn composer_keeps_attachment_only_and_queued_send_and_disabled_stop() -> Result<(), String> {
    use boki_app::ui::{Composer, ComposerIds, composer};

    #[component]
    fn ComposerHarness() -> impl IntoElement {
        ensure_boki_theme();
        let draft = signal(SharedString::default());
        let loaded = signal(false);
        let running = signal(false);
        let disabled = signal(false);
        let sent = signal(0u32);
        let stopped = signal(0u32);
        harness_window(move || {
            view()
                .child(composer(
                    Composer {
                        ids: ComposerIds {
                            input: "policy-input",
                            send: "policy-send",
                            stop: "policy-stop",
                        },
                        placeholder: computed(|| "Message".into()),
                        draft: computed(move || draft.get()),
                        loaded: computed(move || loaded.get()),
                        disabled: computed(move || disabled.get()),
                        running: computed(move || running.get()),
                        on_change: move |next| draft.set(next),
                        on_send: move || sent.set(sent.get_untracked() + 1),
                        on_stop: Box::new(move || stopped.set(stopped.get_untracked() + 1)),
                        on_key: Box::new(|_| {}),
                    },
                    view(),
                    view(),
                    view(),
                ))
                .child(
                    nsh_base::button()
                        .test_id("policy-attach")
                        .child(text("Toggle attachment"))
                        .on_press(move || loaded.set(!loaded.get_untracked())),
                )
                .child(
                    nsh_base::button()
                        .test_id("policy-running")
                        .child(text("Toggle running"))
                        .on_press(move || running.set(!running.get_untracked())),
                )
                .child(
                    nsh_base::button()
                        .test_id("policy-block")
                        .child(text("Toggle blocked"))
                        .on_press(move || disabled.set(!disabled.get_untracked())),
                )
                .child(text(move || {
                    SharedString::from(format!("Sent {} / stopped {}", sent.get(), stopped.get()))
                }))
                .into_element()
        })
    }

    let mut app = start_harness::<ComposerHarness>(desktop_os(), 1280.0);
    app.wait_for("id:policy-input")?;
    assert!(!app.screen().enabled("id:policy-send")?);
    app.press("id:policy-attach")?;
    assert!(app.screen().enabled("id:policy-send")?);
    app.press("id:policy-send")?;
    app.wait_for("Sent 1 / stopped 0")?;
    app.press("id:policy-running")?;
    app.wait_for("id:policy-stop")?;
    assert!(app.screen().enabled("id:policy-send")?);
    assert!(app.screen().enabled("id:policy-stop")?);
    app.press("id:policy-send")?;
    app.press("id:policy-stop")?;
    app.wait_for("Sent 2 / stopped 1")?;
    app.press("id:policy-block")?;
    assert!(!app.screen().enabled("id:policy-send")?);
    assert!(!app.screen().enabled("id:policy-stop")?);
    app.press("id:policy-block")?;
    app.press("id:policy-attach")?;
    assert!(!app.screen().enabled("id:policy-send")?);
    app.type_text("id:policy-input", "next")?;
    assert!(app.screen().enabled("id:policy-send")?);
    app.press_key("Enter")?;
    app.wait_for("Sent 3 / stopped 1")?;
    Ok(())
}

#[test]
fn message_boxes_are_as_high_with_a_microphone_as_without() -> Result<(), String> {
    use boki_app::ui::{Composer, ComposerIds, composer, icon_btn};

    fn message_box(input: &'static str, tools: AnyElement) -> impl IntoElement {
        composer(
            Composer {
                ids: ComposerIds {
                    input,
                    send: "send",
                    stop: "stop",
                },
                placeholder: computed(|| "Message".into()),
                draft: computed(SharedString::default),
                loaded: computed(|| false),
                disabled: computed(|| false),
                running: computed(|| false),
                on_change: |_| {},
                on_send: || {},
                on_stop: Box::new(|| {}),
                on_key: Box::new(|_| {}),
            },
            view(),
            view(),
            tools,
        )
    }

    #[component]
    fn BoxesHarness() -> impl IntoElement {
        ensure_boki_theme();
        harness_window(|| {
            view()
                .app_class("flex-1 flex-row items-end")
                .child(message_box("plain", view().into_element()))
                .child(message_box(
                    "spoken",
                    icon_btn("mic", "mic", "voice.start", false, || {}).into_element(),
                ))
                .into_element()
        })
    }

    let mut app = start_harness::<BoxesHarness>(Os::MacOs, 1280.0);
    app.wait_for("id:mic")?;
    let top = |id: &str| -> Result<Points, String> {
        Ok(app
            .screen()
            .layout(id)?
            .ok_or("not laid out")?
            .bounds
            .origin
            .y)
    };
    assert_eq!(top("id:plain")?, top("id:spoken")?);
    Ok(())
}

#[test]
fn desktop_grants_the_main_role_only_after_confirmation() -> Result<(), String> {
    use boki_app::store::{AgentState, DesktopTab, LocalAgent, StoreBackend};
    use std::sync::Mutex;

    static ALLOWED: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
    struct Allows(BokiStore);
    impl StoreBackend for Allows {
        fn brain_maintenance(&self, request: boki_app::store::BrainRequest) {
            use boki_app::store::{BrainOffer, BrainRequest};
            self.0.update(|s| {
                s.checking_brains = false;
                s.brain_pending = None;
                match request {
                    BrainRequest::Check => {
                        s.brain_offers.insert("dsh".into(), BrainOffer::Install);
                        s.brain_offers
                            .insert("claude".into(), BrainOffer::Update("2.3.4".into()));
                    }
                    BrainRequest::Install(id) => {
                        assert_eq!(id, "dsh");
                        s.brain_offers.remove(&id);
                    }
                    BrainRequest::Update(id) => {
                        assert_eq!(id, "claude");
                        s.brain_offers.remove(&id);
                    }
                }
            });
        }

        fn allow_agent(&self, id: &str, may: bool) {
            ALLOWED.lock().expect("allowed").push((id.to_owned(), may));
            self.0.update(|s| {
                let mut agents = s.agents.iter_mut();
                if let Some(agent) = agents.find(|a| a.id == id) {
                    agent.allowed = may;
                }
            });
        }
    }

    #[component]
    fn AgentsHarness() -> impl IntoElement {
        ensure_boki_theme();
        let agent = |id: &str, state, never_asks: bool| LocalAgent {
            id: id.into(),
            version: Some("1.2.3".into()),
            state,
            subscribed: !never_asks,
            never_asks,
            can_only_read: !never_asks,
            effort: false,
            allowed: false,
            can_resume: true,
            models: Vec::new(),
        };
        let store = BokiStore::new_with_state(BokiState {
            desktop_tab: DesktopTab::Providers,
            agents: vec![
                agent("claude", AgentState::Ready, false),
                agent("codex", AgentState::SignedOut, false),
                agent("opencode", AgentState::Ready, true),
                LocalAgent {
                    can_only_read: false,
                    subscribed: false,
                    ..agent("grok", AgentState::Ready, false)
                },
            ],
            ..BokiState::default()
        });
        store.attach_backend(std::rc::Rc::new(Allows(store)));
        provide_context(store);
        harness_window(|| boki_app::desktop::desktop_shell().into_element())
    }

    let mut app = start_harness::<AgentsHarness>(Os::MacOs, 1100.0);
    app.wait_for("id:desktop-providers-panel")?;
    app.wait_for("OpenCode")?;
    app.wait_for("Signed out")?;
    app.wait_for("Grok Build")?;
    app.wait_for("Signed in · Uses its own permissions")?;
    app.wait_for("Update to 2.3.4")?;
    app.wait_for("DeepSeek Harness")?;
    app.press("id:desktop-agent-update")?;
    app.press("id:desktop-agent-install")?;
    assert!(app.press("id:desktop-agent-install").is_err());
    assert!(app.press("id:desktop-agent-allow >> nth=1").is_err());
    app.on_dialog(|_| DialogAnswer::Press("Cancel".into()));
    app.press("id:desktop-agent-allow")?;
    assert!(ALLOWED.lock().expect("allowed").is_empty());
    app.on_dialog(|_| DialogAnswer::Press("Allow".into()));
    app.press("id:desktop-agent-allow")?;
    app.press("id:desktop-agent-allow")?;
    let expected = [
        ("opencode".to_owned(), true),
        ("opencode".to_owned(), false),
    ];
    assert_eq!(*ALLOWED.lock().expect("allowed"), expected);
    Ok(())
}

#[test]
fn desktop_adds_a_model_from_a_known_service() -> Result<(), String> {
    use boki_app::store::{
        DesktopTab, Lookup, ProviderAccess, ProviderDraft, ProviderModel, ProviderPreset,
        ProviderRoute, StoreBackend,
    };
    use std::sync::Mutex;

    static SAVED: Mutex<Vec<(ProviderDraft, String)>> = Mutex::new(Vec::new());
    struct Service(BokiStore);
    impl StoreBackend for Service {
        fn list_provider_presets(&self) {
            let preset =
                |vendor: &str, plan: Option<&'static str>, name: &str, access, routes: &[_]| {
                    ProviderPreset {
                        vendor: vendor.to_owned().into(),
                        plan: plan.map(Into::into),
                        name: name.to_owned().into(),
                        access,
                        routes: routes
                            .iter()
                            .map(
                                |&(protocol, url): &(&'static str, &'static str)| ProviderRoute {
                                    protocol,
                                    base_url: url.into(),
                                },
                            )
                            .collect(),
                    }
                };
            let routes = [
                ("openai-chat", "https://plan.example/v1"),
                ("anthropic-messages", "https://plan.example/anthropic"),
            ];
            let found = vec![
                preset(
                    "maker",
                    None,
                    "Maker",
                    ProviderAccess::Api,
                    &[("openai-chat", "https://maker.example/v1")],
                ),
                preset(
                    "maker",
                    Some("coding"),
                    "Maker Plan",
                    ProviderAccess::Api,
                    &routes,
                ),
                preset(
                    "shelf",
                    None,
                    "Shelf",
                    ProviderAccess::Local,
                    &[("openai-chat", "http://127.0.0.1:9/v1")],
                ),
            ];
            self.0.update(|s| s.provider_presets = Lookup::Ready(found));
        }
        fn list_provider_models(&self, _draft: ProviderDraft, key: &str, ticket: u64) {
            assert_eq!(key, "sk-plan");
            self.0.update(|s| {
                assert_eq!(s.provider_models_ticket, ticket);
                s.provider_models = Lookup::Ready(vec![
                    ProviderModel {
                        id: "alpha".into(),
                        protocols: vec!["openai-chat"],
                    },
                    ProviderModel {
                        id: "beta".into(),
                        protocols: vec!["anthropic-messages"],
                    },
                ]);
            });
        }
        fn save_provider(&self, draft: ProviderDraft, key: &str) {
            SAVED.lock().expect("saved").push((draft, key.to_owned()));
        }
    }

    #[component]
    fn CatalogHarness() -> impl IntoElement {
        ensure_boki_theme();
        let mut state = bot_with_a_plugin();
        state.desktop_tab = DesktopTab::Providers;
        state.providers[0].name = "maker-coding".into();
        let store = BokiStore::new_with_state(state);
        store.attach_backend(std::rc::Rc::new(Service(store)));
        provide_context(store);
        harness_window(|| boki_app::desktop::desktop_shell().into_element())
    }

    let mut app = start_harness::<CatalogHarness>(Os::MacOs, 1100.0);
    app.wait_for("Subscriptions")?;
    app.wait_for("API")?;
    app.press("id:desktop-provider-add-btn")?;
    app.wait_for("Coding plans")?;
    app.wait_for("Local models")?;
    app.type_text("id:desktop-provider-search", "maker pl")?;
    app.press("id:desktop-provider-preset")?;
    // The service is known, so nothing asks how to reach it.
    assert!(app.press("id:desktop-provider-url-input").is_err());
    assert!(!app.screen().enabled("id:desktop-provider-models-btn")?);
    app.type_text("id:desktop-provider-key-input", "sk-plan")?;
    app.press("id:desktop-provider-models-btn")?;
    app.type_text("id:desktop-provider-model-input", "be")?;
    assert!(!app.screen().shows("alpha"));
    app.press("id:desktop-provider-model")?;
    app.press("id:desktop-provider-save-btn")?;
    app.wait_for("id:desktop-providers-panel")?;

    // A server on this computer: its address can be another one, and it needs no key.
    app.press("id:desktop-provider-add-btn")?;
    app.type_text("id:desktop-provider-search", "shelf")?;
    app.press("id:desktop-provider-preset")?;
    app.wait_for("id:desktop-provider-url-input")?;
    app.type_text("id:desktop-provider-model-input", "mine")?;
    app.press("id:desktop-provider-save-btn")?;

    let plan = ProviderDraft {
        // The first name is taken.
        name: "maker-coding-2".into(),
        vendor: Some("maker".into()),
        plan: Some("coding".into()),
        protocol: "anthropic-messages".into(),
        base_url: "https://plan.example/anthropic".into(),
        model: "beta".into(),
        ..ProviderDraft::default()
    };
    let local = ProviderDraft {
        name: "shelf".into(),
        vendor: Some("shelf".into()),
        protocol: "openai-chat".into(),
        base_url: "http://127.0.0.1:9/v1".into(),
        model: "mine".into(),
        key_optional: true,
        ..ProviderDraft::default()
    };
    let expected = [(plan, "sk-plan".to_owned()), (local, String::new())];
    assert_eq!(*SAVED.lock().expect("saved"), expected);
    Ok(())
}

/// The whole window with a Host of its own, in a folder of its own. `BOKI_WORKER_BIN` names the worker.
#[test]
#[ignore = "talks to a real agent that is installed and signed in"]
fn a_new_boki_answers_with_an_installed_agent() -> Result<(), String> {
    #[component]
    fn Whole() -> impl IntoElement {
        ensure_boki_theme();
        let store = BokiStore::new_with_state(BokiState::new_desktop_initializing());
        provide_context(store);
        boki_app::desktop_runtime::attach_desktop_backend(store);
        nsh_core::element::desktop::window()
            .id("main")
            .content(boki_app::desktop::desktop_shell)
    }
    let mut app = Headless::start(EngineConfig {
        viewport: Size::new(Points(1200.0), Points(780.0)),
        environment: Environment {
            os: Os::MacOs,
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<Whole>())
    })
    .map_err(|e| e.to_string())?;
    let long = Duration::from_secs(90);
    app.wait_for_within("id:desktop-tray-badge >> text:Ready", long)?;
    app.type_text(
        "id:desktop-composer-input",
        "What is 17 times 3? Reply with only the number.",
    )?;
    app.press("id:desktop-send-btn")?;
    app.wait_for_within("id:desktop-message-list >> text:51", long)
}
