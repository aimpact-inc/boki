//! Code mode against a made-up `hc`. Its messages have the shapes that `hc` 0.1.23 sends.
#![cfg(target_os = "macos")]

mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use boki_app::bridge::{PersonalHostConfig, RuntimeSource};
use boki_app::code::CodeStore;
use boki_app::code::install::{Env, Found, HcStore, Setup};
use boki_app::desktop::desktop_shell;
use boki_app::managed::{
    Action, Checking, OnNewBase, Phase, REVIEWER, Report, ReviewHandle, ReviewRecovery, Work,
    WorkAction,
};
use boki_app::store::{
    ApprovalChoice, ApprovalTier, BokiState, BokiStore, DesktopTab, NeedsYouReason,
    PendingApproval, StoreBackend, ThreadKind, ThreadStatus, ThreadSummary, TurnId,
};
use boki_app::tasks::{CoreSocket, DependencyError};
use boki_app::ui::ensure_boki_theme;
use byok_kernel::TenantId;
use common::code::CodeFixture;
use common::host::open_real_host;
use nsh_core::geometry::{Points, Size};
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_engine::{EngineConfig, Environment, Root};
use nsh_testing::{DialogAnswer, Headless};
use serde_json::{Value, json};

const DATA: u8 = 0;
const CREDIT: u8 = 1;
const RESIZE: u8 = 3;
const AUTOMATIC_INPUT: u8 = 6;

fn terminal(address: &str, app: Option<&str>, state: &str, title: &str) -> Value {
    json!({
        "address": address, "argv": ["/bin/zsh"], "cols": 80, "rows": 24, "created_ms": 1,
        "cwd": "/work/alpha", "exit_code": null, "keep": false, "labels": {}, "name": null,
        "state": "live", "title": title, "turn": 0, "screen": "exact",
        "status": app.map(|app| json!({"app": app, "state": state})),
        "status_ms": app.map(|_| 5),
        "foreground": {"pid": 7, "name": "node", "argv": ["node"], "cwd": "/work/alpha"},
    })
}

fn status(address: &str, state: &str) -> Value {
    status_at(address, state, 9)
}

fn status_at(address: &str, state: &str, ms: u64) -> Value {
    json!({"seq": 2, "terminal": address, "type": "status", "data": {
        "records": {}, "reported": true, "status_ms": ms,
        "status": {"app": "claude-code", "state": state},
    }})
}

fn terminal_in(folder: &str, address: &str, state: &str, title: &str) -> Value {
    let mut terminal = terminal(address, Some("claude-code"), state, title);
    terminal["foreground"]["cwd"] = json!(folder);
    terminal
}

#[derive(Default)]
struct Core {
    id: &'static str,
    terminals: Vec<Value>,
    features: Vec<&'static str>,
    listeners: Vec<UnixStream>,
    /// What a terminal shows, in the pieces the socket gives it.
    shows: Vec<Vec<u8>>,
    after_credit: Option<Vec<u8>>,
    /// The terminals that were opened, one after the other.
    opened: Vec<String>,
    inspected: bool,
    resumed: Vec<bool>,
    /// The kind and the payload of every frame that came for a terminal.
    heard: Vec<(u8, Vec<u8>)>,
    /// Nobody answers.
    away: bool,
    /// How many came.
    met: usize,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<Core>>);

impl Fake {
    fn lock(&self) -> MutexGuard<'_, Core> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(socket: &PathBuf, terminals: Vec<Value>) -> Self {
        let fake = Self(Arc::new(Mutex::new(Core {
            id: "a",
            terminals,
            features: vec!["framed", "attach", "events", "status", "automatic_input"],
            ..Core::default()
        })));
        let listener = UnixListener::bind(socket).expect("bind");
        let core = fake.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let core = core.clone();
                thread::spawn(move || core.serve(stream));
            }
        });
        fake
    }

    fn serve(&self, mut stream: UnixStream) -> Option<()> {
        self.lock().met += 1;
        if self.lock().away {
            return None;
        }
        let mut from = BufReader::new(stream.try_clone().ok()?);
        let mut line = String::new();
        from.read_line(&mut line).ok()?;
        let hello: Value = serde_json::from_str(&line).ok()?;
        let framed = hello["params"]["framed"] == true;
        let result = json!({
            "generation": 1, "version": "0.1.23", "framed": framed, "methods": [],
            "core": {"id": self.lock().id, "name": "a"}, "features": self.lock().features,
        });
        writeln!(
            stream,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "result": result})
        )
        .ok()?;
        if !framed {
            line.clear();
            from.read_line(&mut line).ok()?;
            let mut core = self.lock();
            let result = json!({"channel": null, "seq": 1, "terminals": core.terminals});
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc": "2.0", "id": 1, "result": result})
            )
            .ok()?;
            core.listeners.push(stream);
            return Some(());
        }
        let (_, asked) = read_frame(&mut from)?;
        let asked: Value = serde_json::from_slice(&asked).ok()?;
        assert_eq!(asked["method"], "terminal.get");
        self.lock().inspected = true;
        let current = self
            .lock()
            .terminals
            .iter()
            .find(|t| t["address"] == asked["params"]["terminal"])?
            .clone();
        let reply = json!({"jsonrpc":"2.0","id":1,"result":current}).to_string();
        stream.write_all(&frame(0, DATA, reply.as_bytes())).ok()?;
        let (_, asked) = read_frame(&mut from)?;
        let asked: Value = serde_json::from_slice(&asked).ok()?;
        assert_eq!(asked["method"], "terminal.attach");
        let address = &asked["params"]["terminal"];
        let terminal = {
            let mut core = self.lock();
            core.opened.push(address.as_str()?.to_owned());
            core.resumed.push(asked["params"]["resumed"] == true);
            core.terminals
                .iter()
                .find(|t| t["address"] == *address)?
                .clone()
        };
        let result = json!({
            "channel": 4, "automatic_input": true, "resize_notifications": false,
            "terminal": terminal,
        });
        let reply = json!({"jsonrpc": "2.0", "id": 1, "result": result}).to_string();
        stream.write_all(&frame(0, DATA, reply.as_bytes())).ok()?;
        for piece in self.lock().shows.clone() {
            stream.write_all(&piece).ok()?;
            thread::sleep(Duration::from_millis(15));
        }
        while let Some(heard) = read_frame(&mut from) {
            let after = {
                let mut core = self.lock();
                let got_credit = heard.0 == CREDIT;
                core.heard.push(heard);
                if got_credit {
                    core.after_credit.take()
                } else {
                    None
                }
            };
            if let Some(after) = after {
                stream.write_all(&after).ok()?;
            }
        }
        Some(())
    }

    fn tell(&self, event: &Value) {
        let line = json!({"jsonrpc": "2.0", "method": "event", "params": event}).to_string();
        for listener in &mut self.lock().listeners {
            let _ = writeln!(listener, "{line}");
        }
    }

    /// What a quiet connection hears every 15 seconds.
    fn beat(&self) {
        let line = json!({"jsonrpc": "2.0", "method": "heartbeat", "params": {"seq": 2}});
        for listener in &mut self.lock().listeners {
            let _ = writeln!(listener, "{line}");
        }
    }

    /// Every connection breaks; new ones are taken.
    fn hang_up(&self) {
        for listener in self.lock().listeners.drain(..) {
            let _ = listener.shutdown(std::net::Shutdown::Both);
        }
    }

    fn opened(&self) -> Vec<String> {
        self.lock().opened.clone()
    }

    fn heard(&self, kind: u8) -> Vec<u8> {
        let core = self.lock();
        core.heard
            .iter()
            .filter(|(k, _)| *k == kind)
            .flat_map(|(_, bytes)| bytes.clone())
            .collect()
    }
}

fn frame(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = channel.to_le_bytes().to_vec();
    frame.push(kind);
    frame.extend(u32::try_from(payload.len()).unwrap().to_le_bytes());
    frame.extend(payload);
    frame
}

/// The terminal shows this once it is open. What is typed before goes nowhere.
const ASKS: &str = "Shall I go on?";

fn asks(core: &mut Core) {
    core.shows.push(frame(4, DATA, ASKS.as_bytes()));
}

fn read_frame(from: &mut impl std::io::Read) -> Option<(u8, Vec<u8>)> {
    let mut head = [0; 9];
    from.read_exact(&mut head).ok()?;
    let length = u32::from_le_bytes(head[5..].try_into().unwrap());
    let mut payload = vec![0; length as usize];
    from.read_exact(&mut payload).ok()?;
    Some((head[4], payload))
}

/// The window finds its socket here, so one test runs at a time.
static SOCKET: Mutex<Option<(PathBuf, bool)>> = Mutex::new(None);
/// Where it looks for `hc`, and its data. Never this computer's own.
static SETUP: Mutex<Option<(Setup, PathBuf)>> = Mutex::new(None);
/// What the login shell says, none where it does not.
static SHELL: Mutex<Option<Env>> = Mutex::new(None);
/// How often it was asked.
static ASKED: AtomicUsize = AtomicUsize::new(0);
/// The core that the window settles on, for a Host beside it.
static CORE: Mutex<Option<CoreSocket>> = Mutex::new(None);
static TURN: Mutex<()> = Mutex::new(());
static ACCESS: Mutex<Option<tokio::sync::watch::Sender<Option<DependencyError>>>> =
    Mutex::new(None);

#[component]
fn Window() -> impl IntoElement {
    ensure_boki_theme();
    let store = BokiStore::new_with_state(BokiState {
        tray_ready: true,
        desktop_tab: DesktopTab::Team,
        ..BokiState::default()
    });
    let socket = SOCKET.lock().unwrap().clone();
    let cold = socket.as_ref().is_some_and(|(_, cold)| *cold);
    let board = BoardFixture {
        store,
        cold,
        active: std::cell::Cell::new(cold),
        ..Default::default()
    };
    if let Some(prepare) = BOARD.lock().unwrap().take() {
        prepare(&board);
    }
    store.attach_backend(std::rc::Rc::new(board));
    provide_context(store);
    let (access, events) = tokio::sync::watch::channel(cold.then_some(DependencyError::GhOffline));
    *ACCESS.lock().unwrap() = Some(access);
    if let Some((setup, data)) = SETUP.lock().unwrap().clone() {
        let (settle, socket) = CoreSocket::settling();
        *CORE.lock().unwrap() = Some(socket.clone());
        let code = CodeStore::follow_with_access(socket, events);
        provide_context(code);
        provide_context(HcStore::follow(setup, data, code, settle));
    } else if let Some((socket, _)) = socket {
        provide_context(CodeStore::follow_with_access(socket, events));
    }
    nsh_core::element::desktop::window()
        .id("main")
        .content(|| view().flex_1().child(desktop_shell()))
}

struct Test {
    app: Headless,
    core: Fake,
    _socket: tempfile::TempDir,
    _turn: MutexGuard<'static, ()>,
}

fn open(terminals: Vec<Value>, prepare: impl FnOnce(&mut Core)) -> Test {
    open_with_task(terminals, prepare, false)
}

fn open_with_task(terminals: Vec<Value>, prepare: impl FnOnce(&mut Core), cold: bool) -> Test {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    LIMITED.lock().unwrap().clear();
    // The path of a socket has to be short.
    let dir = tempfile::tempdir_in("/tmp").expect("a directory");
    let socket = dir.path().join("hc.sock");
    let core = Fake::start(&socket, terminals);
    prepare(&mut core.lock());
    *SOCKET.lock().unwrap() = Some((socket, cold));
    *SETUP.lock().unwrap() = None;
    let mut app = start();
    app.wait_for("id:home-page").expect("a window");
    Test {
        app,
        core,
        _socket: dir,
        _turn: turn,
    }
}

fn start() -> Headless {
    Headless::start(EngineConfig {
        viewport: Size::new(Points(1280.0), Points(820.0)),
        environment: Environment {
            os: Os::MacOs,
            ..Environment::default()
        },
        ..EngineConfig::new(Root::of::<Window>())
    })
    .expect("start")
}

const SOON: Duration = Duration::from_secs(5);

impl Test {
    /// Nothing is listed until `hc` has answered.
    fn enter_code(&mut self) -> Result<(), String> {
        let words: Value = serde_json::from_str(include_str!("../locales/en.json")).unwrap();
        let checking = words["code.checking"].as_str().unwrap();
        self.app.press("id:mode-code")?;
        self.app.wait_until("an answer of hc", SOON, |screen| {
            let mut texts = screen.texts().into_iter();
            !texts.any(|it| it.contains(checking))
        })
    }
}

fn rows(app: &Headless) -> usize {
    app.screen().count("id:code-session").expect("a selector")
}

#[test]
fn only_the_agents_of_this_computer_are_listed() -> Result<(), String> {
    let mut finished = terminal("t4", Some("codex"), "idle", "Finished");
    finished["state"] = json!("finished");
    let mut t = open(
        vec![
            terminal("t1", Some("claude-code"), "working", "✳ Fix the build"),
            terminal("t2", None, "", "A shell"),
            terminal("box/t3", Some("codex"), "idle", "Elsewhere"),
            finished,
            terminal("t5", Some("pi"), "idle", ""),
        ],
        |_| {},
    );
    t.enter_code()?;
    t.app.wait_for("Fix the build")?;
    t.app.wait_for("Claude Code · Working")?;
    t.app.wait_for("Pi · Quiet")?;
    assert_eq!(rows(&t.app), 2);
    // Nothing is opened, and so nothing resized, before the user chooses.
    assert!(t.core.lock().heard.is_empty());
    Ok(())
}

#[test]
fn an_agent_that_asks_is_counted() -> Result<(), String> {
    let mut t = open(
        vec![terminal("t1", Some("claude-code"), "working", "Fix")],
        |_| {},
    );
    t.enter_code()?;
    t.app.wait_for("Claude Code · Working")?;
    assert!(
        !t.app
            .screen()
            .matches("label:1 waiting for you")
            .unwrap_or(false)
    );
    t.core.tell(&status("t1", "blocked"));
    // It carries a state of the agent, not of the terminal.
    t.core
        .tell(&json!({"seq": 3, "terminal": "t1", "type": "turn",
        "data": {"state": "blocked", "turn": 1}}));
    t.app.wait_for("Claude Code · Needs you · alpha")?;
    t.app.wait_for("label:1 waiting for you")?;
    Ok(())
}

/// The texts of the sidebar's list.
fn listed(app: &Headless) -> Vec<String> {
    app.screen()
        .match_texts("id:code-sessions >> text:/./")
        .expect("a selector")
}

/// Where `words` stand in the sidebar's list.
fn order(app: &Headless, words: &str) -> usize {
    let texts = listed(app);
    texts
        .iter()
        .position(|text| *text == words)
        .unwrap_or_else(|| panic!("no {words} in {texts:?}"))
}

#[test]
fn what_waits_for_the_user_stands_on_top() -> Result<(), String> {
    let mut asks = terminal("t2", Some("codex"), "blocked", "Asks");
    asks["foreground"]["cwd"] = json!("/work/beta");
    let mut t = open(
        vec![terminal("t1", Some("claude-code"), "idle", "Rests"), asks],
        |_| {},
    );
    t.enter_code()?;
    // It is away from its project, so it names it.
    t.app.wait_for("Codex · Needs you · beta")?;
    assert!(order(&t.app, "Asks") < order(&t.app, "Rests"));
    assert!(listed(&t.app).iter().all(|text| *text != "beta"));

    t.core.tell(&status("t1", "blocked"));
    t.core.tell(
        &json!({"seq": 3, "terminal": "t2", "type": "status", "data": {
            "status_ms": 10, "status": {"app": "codex", "state": "working"},
        }}),
    );
    t.app.wait_for("Codex · Working")?;
    t.app.wait_for("Claude Code · Needs you · alpha")?;
    assert!(order(&t.app, "Rests") < order(&t.app, "beta"));
    assert!(order(&t.app, "beta") < order(&t.app, "Asks"));
    assert_eq!(rows(&t.app), 2);
    Ok(())
}

/// How many lines of the Inbox say `words`.
fn inbox(app: &Headless, words: &str) -> usize {
    app.screen()
        .count(&format!("id:code-inbox-row >> text:/{words}/"))
        .expect("a selector")
}

const FIVE: &str = "label:5 waiting for you";

#[test]
fn the_inbox_shows_what_waits_in_many_projects() -> Result<(), String> {
    let states = |n: usize| match n {
        0..3 => "blocked",
        3..5 => "error",
        5..9 => "done",
        _ => "working",
    };
    let terminals = (0..60).map(|n| {
        let folder = format!("/work/p{:02}", n % 26);
        terminal_in(
            &folder,
            &format!("t{n}"),
            states(n),
            &format!("Task {n:02}"),
        )
    });
    let mut t = open(terminals.collect(), |core| {
        core.shows.push(frame(4, DATA, b"Results on screen"));
    });
    t.app.wait_for(FIVE)?;
    t.enter_code()?;
    t.app.wait_for("id:code-inbox-page")?;
    let counts = |app: &Headless| {
        (
            inbox(app, "Needs you"),
            inbox(app, "Didn’t finish"),
            inbox(app, "Ready for you"),
        )
    };
    assert_eq!(counts(&t.app), (3, 2, 4));
    t.app.wait_for("51 in progress")?;

    // The same once more, and then something that shows it was heard.
    for n in 0..9 {
        t.core.tell(&status_at(&format!("t{n}"), states(n), 5));
    }
    t.core
        .tell(&json!({"seq": 3, "terminal": "t59", "type": "title",
        "data": {"title": "Another title"}}));
    t.app.wait_for("Another title")?;
    assert_eq!(counts(&t.app), (3, 2, 4));
    t.core.hang_up();
    t.app.wait_for_within("Task 59", SOON)?;
    assert_eq!(counts(&t.app), (3, 2, 4));
    t.app.wait_for(FIVE)?;
    assert!(t.core.opened().is_empty());

    // One project: what waits elsewhere still counts, and says so.
    t.app.wait_for("label:22 more projects, waiting for you")?;
    t.app.press("id:code-projects >> text:p00")?;
    t.app.wait_for("Inbox · p00")?;
    assert_eq!(counts(&t.app), (1, 0, 0));
    t.app.wait_for("4 waiting for you in other projects")?;
    t.app.wait_for(FIVE)?;
    t.app.press("id:code-show-all")?;
    assert!(t.core.opened().is_empty());

    // A result is new until it is opened.
    t.app.press("id:code-inbox-row >> text:Task 05")?;
    t.app.wait_for("id:terminal")?;
    let core = t.core.clone();
    t.app
        .wait_until("the terminal", SOON, |_| core.opened() == ["t5"])?;
    t.app.wait_for("Results on screen")?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(counts(&t.app), (3, 2, 3));

    // What waits goes on waiting until its state changes.
    t.app.press("id:code-inbox-row >> text:Task 00")?;
    t.app
        .wait_until("the terminal", SOON, |_| core.opened() == ["t5", "t0"])?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(counts(&t.app), (3, 2, 3));
    t.app.wait_for(FIVE)?;
    t.core.tell(&status("t0", "working"));
    t.app.wait_for("label:4 waiting for you")?;
    assert_eq!(counts(&t.app), (2, 2, 3));
    assert_eq!(core.opened(), ["t5", "t0"]);

    // The one whose result was opened goes on, and has another.
    t.core.tell(&status_at("t5", "working", 10));
    t.app.wait_for("53 in progress")?;
    t.core.tell(&status_at("t5", "done", 11));
    t.app.wait_for("52 in progress")?;
    assert_eq!(counts(&t.app), (2, 2, 4));
    Ok(())
}

#[test]
fn a_later_result_stays_unread_until_the_terminal_shows_it() -> Result<(), String> {
    let mut t = open(
        vec![terminal("t1", Some("claude-code"), "done", "Earlier")],
        |core| {
            core.shows.push(frame(4, DATA, b"old result only"));
        },
    );
    t.enter_code()?;
    t.app.wait_for("id:code-inbox-row >> text:Earlier")?;
    t.app.press("id:code-inbox-row >> text:Earlier")?;
    t.app.wait_for("old result only")?;
    t.core.tell(&status_at("t1", "working", 10));
    t.core.tell(&status_at("t1", "done", 11));
    t.core
        .tell(&json!({"seq": 3, "terminal": "t1", "type": "title", "data": {"title": "Later"}}));
    t.app.wait_for("Later")?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(inbox(&t.app, "Ready for you"), 1);

    // Reattaching to a snapshot that still describes the earlier result is insufficient.
    t.app.press("id:code-inbox-row >> text:Later")?;
    t.app.wait_for("old result only")?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(inbox(&t.app, "Ready for you"), 1);

    {
        let mut core = t.core.lock();
        core.terminals[0]["status_ms"] = json!(11);
        core.shows = vec![frame(4, DATA, b"new result")];
    }
    t.app.press("id:code-inbox-row >> text:Later")?;
    t.app.wait_for("new result")?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(inbox(&t.app, "Ready for you"), 0);
    Ok(())
}

#[test]
fn clearing_an_attached_screen_does_not_acknowledge_a_result() -> Result<(), String> {
    let mut t = open(
        vec![terminal(
            "t1",
            Some("claude-code"),
            "done",
            "Awaiting result",
        )],
        |core| {
            core.shows
                .push(frame(4, DATA, b"\x1b[2J\x1b[H\x1b]0;Not body text\x07"));
        },
    );
    t.enter_code()?;
    t.app.press("id:code-inbox-row >> text:Awaiting result")?;
    let core = t.core.clone();
    t.app.wait_until("control bytes consumed", SOON, |_| {
        !core.heard(CREDIT).is_empty()
    })?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(inbox(&t.app, "Ready for you"), 1);
    Ok(())
}

#[test]
fn live_bytes_cannot_acknowledge_a_blank_attach_paint() -> Result<(), String> {
    for queued in [true, false] {
        let mut t = open(
            vec![terminal(
                "t1",
                Some("claude-code"),
                "done",
                "Awaiting result",
            )],
            |core| {
                let mut paint = frame(4, DATA, b"\x1b[2J\x1b[H");
                let live = frame(4, DATA, b"unrelated live output");
                if queued {
                    paint.extend(live);
                } else {
                    core.after_credit = Some(live);
                }
                core.shows.push(paint);
            },
        );
        t.enter_code()?;
        t.app.press("id:code-inbox-row >> text:Awaiting result")?;
        t.app.wait_for("unrelated live output")?;
        t.app.press("id:code-back")?;
        t.app.wait_for("id:code-inbox-page")?;
        assert_eq!(inbox(&t.app, "Ready for you"), 1);
    }
    Ok(())
}

#[test]
fn an_older_attach_does_not_restore_an_already_seen_badge() -> Result<(), String> {
    let mut t = open(
        vec![terminal("t1", Some("claude-code"), "done", "Viewed")],
        |core| {
            core.terminals[0]["status_ms"] = json!(11);
            core.shows = vec![frame(4, DATA, b"seen result version 11")];
        },
    );
    t.enter_code()?;
    t.app.press("id:code-inbox-row >> text:Viewed")?;
    t.app.wait_for("seen result version 11")?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(inbox(&t.app, "Ready for you"), 0);
    {
        let mut core = t.core.lock();
        core.terminals[0]["status_ms"] = json!(10);
        core.shows = vec![frame(4, DATA, b"stale result version 10")];
    }
    t.app.press("id:code-session >> text:Viewed")?;
    t.app.wait_for("stale result version 10")?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(inbox(&t.app, "Ready for you"), 0);
    Ok(())
}

#[test]
fn a_displayed_result_can_be_known_before_its_subscription_event() -> Result<(), String> {
    let mut t = open(
        vec![terminal("t1", Some("claude-code"), "working", "Lagging")],
        |_| {},
    );
    t.enter_code()?;
    t.app.wait_for("id:code-session >> text:Lagging")?;
    {
        let mut core = t.core.lock();
        core.terminals[0]["status"]["state"] = json!("done");
        core.terminals[0]["status_ms"] = json!(11);
        core.shows = vec![frame(4, DATA, b"result ahead of the subscription")];
    }
    t.app.press("id:code-session >> text:Lagging")?;
    t.app.wait_for("result ahead of the subscription")?;
    // An older notification arriving late must not start another viewer.
    t.core.tell(&status_at("t1", "done", 10));
    t.core
        .tell(&json!({"seq": 3, "terminal":"t1", "type":"title", "data":{"title":"Behind"}}));
    t.app.wait_for("Behind")?;
    t.core.tell(&status_at("t1", "done", 11));
    t.core.tell(
        &json!({"seq": 3, "terminal": "t1", "type": "title", "data": {"title": "Caught up"}}),
    );
    t.app.wait_for("Caught up")?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(inbox(&t.app, "Ready for you"), 0);
    assert_eq!(t.core.opened(), ["t1"]);
    Ok(())
}

#[test]
fn a_result_finishing_in_the_view_is_acknowledged_from_its_current_screen() -> Result<(), String> {
    let mut t = open(
        vec![terminal("t1", Some("claude-code"), "working", "Watched")],
        |core| {
            core.shows = vec![frame(4, DATA, b"still running")];
        },
    );
    t.enter_code()?;
    t.app.press("id:code-session >> text:Watched")?;
    t.app.wait_for("still running")?;
    t.app.type_text("label:Watched", "continue")?;
    let core = t.core.clone();
    t.app
        .wait_until("input reached the original view", SOON, |_| {
            core.heard(DATA) == b"continue"
        })?;
    {
        let mut core = t.core.lock();
        core.terminals[0]["status"]["state"] = json!("done");
        core.terminals[0]["status_ms"] = json!(11);
        core.shows = vec![frame(4, DATA, b"completed while watched")];
    }
    t.core.tell(&status_at("t1", "done", 11));
    t.app.wait_for("completed while watched")?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(inbox(&t.app, "Ready for you"), 0);
    assert_eq!(t.core.opened(), ["t1", "t1"]);
    assert_eq!(t.core.lock().resumed, [false, true]);
    assert_eq!(t.core.heard(DATA), b"continue");
    Ok(())
}

#[test]
fn the_inbox_keeps_a_result_if_its_terminal_never_opens() -> Result<(), String> {
    let mut t = open(
        vec![terminal("t1", Some("codex"), "done", "Unseen")],
        |_| {},
    );
    t.enter_code()?;
    t.app.wait_for("id:code-inbox-row >> text:Unseen")?;
    assert_eq!(inbox(&t.app, "Ready for you"), 1);
    // The subscription lives, but new connections fail.
    t.core.lock().away = true;
    t.app.press("id:code-inbox-row >> text:Unseen")?;
    t.app.wait_for_within("id:code-lost", SOON)?;
    assert!(t.core.opened().is_empty());
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    assert_eq!(inbox(&t.app, "Ready for you"), 1);
    Ok(())
}

#[test]
fn what_waits_in_a_folded_project_is_found_answered_and_gone() -> Result<(), String> {
    let mut t = open(
        vec![
            terminal_in("/work/alpha", "t1", "working", "Stays"),
            terminal_in("/work/beta", "t2", "working", "Asks"),
        ],
        |_| {},
    );
    t.enter_code()?;
    t.app.wait_for("Nothing needs you")?;
    t.app.press("id:code-group >> nth=1")?;
    t.app.wait_for_gone("id:code-sessions >> text:Asks", SOON)?;
    let waiting = |app: &Headless| {
        app.screen()
            .count("label:/^\\d+ waiting for you$/")
            .expect("a selector")
    };
    assert_eq!(waiting(&t.app), 0);

    t.core.tell(&status("t2", "blocked"));
    t.app.wait_for("label:1 waiting for you")?;
    // Beside "Code" and beside "Inbox".
    assert_eq!(waiting(&t.app), 2);
    t.app
        .wait_for("id:code-sessions >> label:beta, waiting for you")?;
    t.app.press("id:code-inbox-row >> text:Asks")?;
    t.app.wait_for("id:terminal")?;
    let core = t.core.clone();
    t.app
        .wait_until("the terminal", SOON, |_| core.opened() == ["t2"])?;
    t.core.tell(&status_at("t2", "working", 10));
    t.app.wait_for("Claude Code · Working")?;
    t.app.press("id:code-back")?;
    t.app.wait_for("Nothing needs you")?;
    assert_eq!(waiting(&t.app), 0);
    assert_eq!(core.opened(), ["t2"]);
    assert!(core.heard(DATA).is_empty());
    Ok(())
}

#[test]
fn without_a_connection_nobody_says_that_nothing_waits() -> Result<(), String> {
    const UNKNOWN: &str = "label:Can’t tell how many wait for you";
    let mut t = open(
        vec![terminal("t1", Some("claude-code"), "blocked", "Asks")],
        |_| {},
    );
    t.enter_code()?;
    t.app.wait_for("label:1 waiting for you")?;
    t.core.lock().away = true;
    t.core.hang_up();
    t.app.wait_for_within(UNKNOWN, SOON)?;
    t.app
        .wait_for("Boki can’t tell what needs you until it reaches them.")?;
    assert!(!t.app.shows("Nothing needs you"));
    t.core.lock().away = false;
    t.app.press("id:code-retry")?;
    t.app.wait_for_within("label:1 waiting for you", SOON)?;
    assert!(!t.app.screen().matches(UNKNOWN)?);
    Ok(())
}

#[test]
fn a_state_that_boki_does_not_know_is_not_all_clear() -> Result<(), String> {
    let mut t = open(
        vec![
            terminal("t1", Some("codex"), "thinking", "Odd"),
            terminal("t2", Some("codex"), "working", "Works"),
        ],
        |_| {},
    );
    t.enter_code()?;
    t.app.wait_for("1 in progress")?;
    assert_eq!(inbox(&t.app, "Status unknown"), 1);
    t.app.wait_for("1 may need you")?;
    assert!(!t.app.shows("Nothing needs you"));
    // It is no more than a guess, so the badge does not count it.
    assert!(!t.app.screen().matches("label:/waiting for you$/")?);
    t.app.press("id:code-inbox-row")?;
    let core = t.core.clone();
    t.app
        .wait_until("the terminal", SOON, |_| core.opened() == ["t1"])?;
    Ok(())
}

#[test]
fn another_terminal_at_the_same_address_is_not_opened() -> Result<(), String> {
    let mut t = open(vec![terminal("t1", Some("codex"), "idle", "First")], |_| {});
    t.enter_code()?;
    t.app.press("id:code-session")?;
    let core = t.core.clone();
    t.app
        .wait_until("the terminal", SOON, |_| core.opened() == ["t1"])?;
    let mut other = terminal("t1", Some("codex"), "idle", "Second");
    other["created_ms"] = json!(2);
    t.core.lock().terminals = vec![other];
    t.core.hang_up();
    t.app.wait_for_within("Second", SOON)?;
    t.app.wait_for("This session has ended")?;
    assert_eq!(core.opened(), ["t1"]);
    Ok(())
}

#[test]
fn the_way_back_leads_to_the_same_line() -> Result<(), String> {
    const LAST: &str = "id:code-inbox-row >> nth=29";
    let terminals = (0..30).map(|n| {
        terminal(
            &format!("t{n:02}"),
            Some("codex"),
            "blocked",
            &format!("Task {n:02}"),
        )
    });
    let mut t = open(terminals.collect(), |_| {});
    t.enter_code()?;
    t.app.wait_for("id:code-inbox-page")?;
    t.app.scroll("id:code-inbox-page", Points(10_000.0))?;
    let at = |app: &Headless| {
        let line = app.screen().layout(LAST).expect("a selector");
        line.expect("the last line").bounds
    };
    let before = at(&t.app);
    t.app.press(LAST)?;
    let core = t.core.clone();
    t.app
        .wait_until("the terminal", SOON, |_| core.opened() == ["t29"])?;
    t.app.press("id:code-back")?;
    t.app.wait_for("id:code-inbox-page")?;
    t.app.settle();
    assert_eq!(at(&t.app), before);
    // The line has the keyboard.
    t.app.press_key("enter")?;
    t.app.wait_until("the same terminal", SOON, |_| {
        core.opened() == ["t29", "t29"]
    })?;
    // By search too, whose field had the keyboard last.
    t.app.press_key("mod+k")?;
    t.app.type_text("text:Go to…", "Inbox")?;
    t.app.press_key("enter")?;
    t.app.wait_for("id:code-inbox-page")?;
    t.app.settle();
    assert_eq!(at(&t.app), before);
    t.app.press_key("enter")?;
    t.app.wait_until("the same terminal", SOON, |_| {
        core.opened() == ["t29", "t29", "t29"]
    })?;
    // To choose a project is not to go back: it starts at the top.
    t.app.press_key("mod+k")?;
    t.app.press("text:alpha, waiting for you")?;
    t.app.wait_for("Inbox · alpha")?;
    t.app.settle();
    let top = at(&t.app);
    assert_ne!(top, before);
    // Also when the Inbox is on screen already.
    t.app.scroll("id:code-inbox-page", Points(10_000.0))?;
    assert_ne!(at(&t.app), top);
    t.app.press("id:code-projects >> text:All")?;
    t.app.wait_until("the top", SOON, |screen| {
        screen
            .layout(LAST)
            .ok()
            .flatten()
            .is_some_and(|line| line.bounds == top)
    })?;
    Ok(())
}

#[test]
fn a_connection_that_returns_leaves_the_keyboard_to_the_search() -> Result<(), String> {
    let mut t = open(
        vec![
            terminal("t1", Some("codex"), "blocked", "First"),
            terminal("t2", Some("codex"), "blocked", "Second"),
        ],
        |_| {},
    );
    t.enter_code()?;
    t.app.press("id:code-inbox-row >> nth=0")?;
    let core = t.core.clone();
    t.app
        .wait_until("the terminal", SOON, |_| core.opened() == ["t1"])?;
    core.lock().away = true;
    core.hang_up();
    t.app.wait_for_within("id:code-retry", SOON)?;
    t.app.press("id:code-back")?;
    t.app.press_key("mod+k")?;
    core.lock().away = false;
    t.app.wait_for_within("id:code-inbox-page", SOON)?;
    t.app.settle();
    // Key by key, because `type_text` would give the field the keyboard itself.
    for key in ["s", "e", "c", "o", "n", "d", "enter"] {
        t.app.press_key(key)?;
    }
    t.app.wait_until("the one looked for", SOON, |_| {
        core.opened() == ["t1", "t2"]
    })?;
    Ok(())
}

#[test]
fn the_way_back_leads_to_the_same_project() -> Result<(), String> {
    let mut t = open(
        vec![
            terminal_in("/work/alpha", "t1", "blocked", "Talk"),
            terminal_in("/work/beta", "t2", "working", "Other"),
        ],
        asks,
    );
    t.enter_code()?;
    t.app.press("id:code-projects >> text:alpha")?;
    t.app.wait_for("Inbox · alpha")?;
    t.app.press("id:code-inbox-row")?;
    t.app.wait_for(ASKS)?;
    // With the keyboard alone, from a terminal that takes every other key.
    t.app.type_text("label:Talk", "inbox")?;
    let core = t.core.clone();
    t.app
        .wait_until("the typing", SOON, |_| core.heard(DATA) == b"inbox")?;
    t.app.press_key("mod+k")?;
    t.app.type_text("text:Go to…", "Inbox")?;
    t.app.press_key("enter")?;
    t.app.wait_for("Inbox · alpha")?;
    assert_eq!(core.heard(DATA), b"inbox");

    t.app.press("id:code-inbox-row")?;
    t.app.wait_for("id:terminal")?;
    // A mounted view can still be checking the instance before its second attach.
    t.app
        .wait_until("the second attach", SOON, |_| core.opened() == ["t1", "t1"])?;
    t.core.lock().terminals.remove(0);
    t.core
        .tell(&json!({"seq": 4, "terminal": "t1", "type": "removed", "data": {}}));
    t.app.wait_for_within("This session has ended", SOON)?;
    t.app.press("id:code-to-inbox")?;
    t.app.wait_for("Inbox · alpha")?;
    // A session of another project is found by its name.
    t.app.press_key("mod+k")?;
    t.app.type_text("text:Go to…", "Other")?;
    t.app.press_key("enter")?;
    t.app
        .wait_until("the other", SOON, |_| core.opened() == ["t1", "t1", "t2"])?;
    Ok(())
}

fn git(at: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args(["-c", "user.name=a", "-c", "user.email=a@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(at)
        .output()
        .expect("git");
    assert!(done.status.success(), "{done:?}");
}

#[test]
fn a_repository_is_one_project_and_a_shared_worktree_one_row() -> Result<(), String> {
    let dir = tempfile::tempdir().expect("a directory");
    let main = dir.path().join("shop");
    std::fs::create_dir_all(main.join("web")).expect("a folder");
    git(&main, &["init", "-q"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "a"]);
    git(&main, &["worktree", "add", "-q", "../shop-checkout"]);
    git(&main, &["worktree", "add", "-q", "../shop-prices"]);
    let at = |address: &str, folder: &str, state: &str, title: &str| {
        let mut terminal = terminal(address, Some("codex"), state, title);
        terminal["foreground"]["cwd"] = json!(dir.path().join(folder));
        terminal
    };
    let mut t = open(
        vec![
            at("t1", "shop", "idle", "In the main folder"),
            at("t2", "shop/web", "idle", "In a part of it"),
            at("t3", "shop-prices", "idle", "Alone in a worktree"),
            at("t4", "shop-checkout", "done", "Writes"),
            at("t5", "shop-checkout", "working", "Reviews"),
        ],
        |_| {},
    );
    t.enter_code()?;
    t.app.wait_for("Codex · Quiet · shop-prices")?;
    let projects = t.app.screen().texts();
    assert_eq!(projects.iter().filter(|text| **text == "shop").count(), 1);
    // The one at work tells what the two are doing.
    t.app.wait_for("shop-checkout")?;
    t.app.wait_for("2 agents · Working")?;
    assert_eq!(rows(&t.app), 3);

    t.app.press("id:code-copy")?;
    t.app.wait_for("Writes")?;
    t.app.wait_for("Reviews")?;
    assert_eq!(rows(&t.app), 5);

    // The one that asks leaves the others.
    t.core.tell(&status("t5", "blocked"));
    t.app.wait_for("Claude Code · Needs you · shop")?;
    t.app.wait_for("Codex · Ready for you · shop-checkout")?;
    assert!(t.app.screen().id("code-copy").is_err());
    Ok(())
}

#[test]
fn the_list_is_built_anew_when_the_connection_returns() -> Result<(), String> {
    let mut t = open(
        vec![terminal("t1", Some("claude-code"), "idle", "First")],
        |_| {},
    );
    t.enter_code()?;
    t.app.wait_for("First")?;
    t.core
        .lock()
        .terminals
        .push(terminal("t2", Some("codex"), "idle", "Second"));
    t.core.hang_up();
    t.app.wait_for_within("Second", SOON)?;
    assert_eq!(rows(&t.app), 2);
    Ok(())
}

#[test]
fn a_core_that_lacks_something_is_not_used() -> Result<(), String> {
    let mut t = open(
        vec![terminal("t1", Some("codex"), "idle", "Hidden")],
        |core| core.features.retain(|f| *f != "automatic_input"),
    );
    t.enter_code()?;
    t.app
        .wait_for("Update your coding terminals to continue.")?;
    assert_eq!(rows(&t.app), 0);
    Ok(())
}

#[test]
fn a_terminal_shows_every_byte_and_tells_typing_from_answers() -> Result<(), String> {
    // One letter over two frames, a frame over two reads, and then two frames in one.
    let letter = "你".as_bytes();
    let mut first = frame(4, DATA, &[b"one ", &letter[..1]].concat());
    let rest = first.split_off(5);
    let both = [
        frame(4, DATA, &[&letter[1..], b" two\r\n"].concat()),
        frame(4, DATA, b"three\r\n\x1b[6n"),
    ]
    .concat();
    // A character that is repeated, with a title between and the count over two frames.
    let line = frame(4, DATA, "\r\n\x1b]0;a title\x07<─\x1b[1".as_bytes());
    let on = frame(4, DATA, b"0b\x1b[m>\x1b[?2004h");
    let mut t = open(
        vec![terminal("t1", Some("claude-code"), "idle", "Talk")],
        |core| core.shows = vec![first, rest, both, line, on],
    );
    t.enter_code()?;
    t.app.wait_for("Talk")?;
    t.app.press("Talk")?;
    t.app.wait_for("three")?;
    let texts = t.app.screen().texts().concat();
    assert!(texts.contains("one 你 twothree"), "{texts}");
    let repeated = format!("<{}>", "─".repeat(11));
    t.app.wait_until("the whole line", SOON, |screen| {
        screen.texts().concat().contains(&repeated)
    })?;
    let core = t.core.clone();
    t.app.wait_until("an answer", SOON, |_| {
        core.heard(AUTOMATIC_INPUT) == b"\x1b[3;1R"
    })?;
    assert!(core.heard(DATA).is_empty());

    t.app.type_text("label:Talk", "yes")?;
    t.app.press_key("enter")?;
    t.app
        .wait_until("the typing", SOON, |_| core.heard(DATA) == b"yes\r")?;
    // Lines that are pasted wait for Enter, as the program asked.
    t.app
        .paste("label:Talk", &nsh_core::PasteEvent::new("a\nb"))?;
    t.app.wait_until("the paste", SOON, |_| {
        core.heard(DATA) == b"yes\r\x1b[200~a\rb\x1b[201~"
    })?;
    assert_eq!(core.heard(AUTOMATIC_INPUT), b"\x1b[3;1R");
    // The size came with the request, and the window has not changed since.
    assert!(core.heard(RESIZE).is_empty());

    // A heartbeat leaves the connection, and with it the terminal, as it is.
    core.beat();
    core.tell(&status("t1", "blocked"));
    t.app.wait_for_within("Claude Code · Needs you", SOON)?;
    assert_eq!(core.lock().listeners.len(), 1);
    Ok(())
}

#[test]
fn each_side_is_found_as_it_was_left() -> Result<(), String> {
    let mut t = open(
        vec![terminal("t1", Some("claude-code"), "idle", "Talk")],
        |_| {},
    );
    t.enter_code()?;
    t.app.wait_for("Talk")?;
    t.app.press("Talk")?;
    t.app.wait_for("id:terminal")?;
    t.app.press("id:open-settings")?;
    t.app.wait_for("id:login-item-switch")?;
    t.app.press("id:nav-tab-chat")?;
    t.app.wait_for("id:terminal")?;
    t.app.press("id:mode-boki")?;
    t.app.wait_for("id:home-page")?;
    t.app.press_key("mod+shift+c")?;
    t.app.wait_for("id:terminal")?;
    // Out of a terminal that has the keyboard.
    t.app.type_text("label:Talk", "a")?;
    t.app.press_key("mod+shift+c")?;
    t.app.wait_for("id:home-page")?;
    Ok(())
}

#[test]
fn without_a_core_there_is_no_code_mode() -> Result<(), String> {
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    *SOCKET.lock().unwrap() = None;
    *SETUP.lock().unwrap() = None;
    let mut app = start();
    app.wait_for("id:home-page")?;
    assert!(app.screen().id("mode-code").is_err());
    Ok(())
}

/// The system looks at a new program before its first run, which can take seconds.
const FIRST_RUN: Duration = Duration::from_secs(30);

/// A home without `hc`, and what Boki has in its bundle.
struct Home {
    dir: tempfile::TempDir,
    _turn: MutexGuard<'static, ()>,
}

impl Home {
    fn new(copy: bool) -> Self {
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir_in("/tmp").expect("a directory");
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let copy = copy.then(|| dir.path().join("Herdr Core.app"));
        if let Some(copy) = &copy {
            program(&copy.join("Contents/MacOS/herdr-core"), "9.9.9");
        }
        says(&[("PATH", "")]);
        *SOCKET.lock().unwrap() = None;
        *SETUP.lock().unwrap() = Some((
            Setup {
                home,
                root: dir.path().join("root"),
                copy,
                own: Env::new(),
                shell: || {
                    ASKED.fetch_add(1, Ordering::SeqCst);
                    SHELL.lock().unwrap().clone()
                },
                patience: FIRST_RUN,
            },
            dir.path().join("data"),
        ));
        Self { dir, _turn: turn }
    }

    /// What the made-up programs were asked to do.
    fn asked(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("home/asked")).unwrap_or_default()
    }

    fn settings(&self) -> Result<Headless, String> {
        let mut app = start();
        app.wait_for("id:home-page")?;
        app.press("id:open-settings")?;
        app.wait_for("id:hc-row")?;
        Ok(app)
    }
}

/// The login shell answers with these.
fn says(set: &[(&str, &str)]) {
    let set = set.iter().map(|(name, value)| (name.into(), value.into()));
    *SHELL.lock().unwrap() = Some(set.collect());
}

/// An `hc` that writes down what it is asked.
fn program(at: &Path, version: &str) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = --version ] && echo 'hc {version}' && exit\necho \"$@\" >> \"$HOME/asked\"\n"
    );
    std::fs::write(at, script).unwrap();
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_copy_that_herdr_did_not_sign_is_never_run() -> Result<(), String> {
    let home = Home::new(true);
    let damaged = "Boki’s own copy is damaged. Install Boki again.";
    // The first start installs by itself.
    let mut app = home.settings()?;
    app.wait_for_within(damaged, FIRST_RUN)?;
    drop(app);
    // The next one leaves it to the user.
    let mut app = home.settings()?;
    app.wait_for_within("Not installed. Code needs it.", FIRST_RUN)?;
    app.press("id:hc-install")?;
    app.wait_for_within(damaged, FIRST_RUN)?;
    assert_eq!(home.asked(), "");
    assert!(!home.dir.path().join("home/.local").exists());
    Ok(())
}

#[test]
fn an_hc_that_is_there_is_only_started() -> Result<(), String> {
    let home = Home::new(true);
    let own = home.dir.path().join("home/.local/bin/herdr-core");
    program(&own, "0.0.9");
    let before = std::fs::read(&own).unwrap();
    let mut app = home.settings()?;
    app.wait_for_within("hc 0.0.9 · Not running", FIRST_RUN)?;
    assert_eq!(home.asked(), "");
    app.press("id:hc-start")?;
    app.wait_until("a start", FIRST_RUN, |_| home.asked() == "server status\n")?;
    app.wait_for_within("hc 0.0.9 · Not running", FIRST_RUN)?;
    assert_eq!(std::fs::read(&own).unwrap(), before);
    Ok(())
}

#[test]
fn a_build_without_a_copy_says_so_in_code() -> Result<(), String> {
    let home = Home::new(false);
    let mut app = start();
    app.wait_for("id:home-page")?;
    app.press("id:mode-code")?;
    app.wait_for_within("Set up coding terminals to use Code.", FIRST_RUN)?;
    app.wait_for("Not installed, and this version of Boki can’t install it.")?;
    assert!(app.screen().id("hc-install").is_err());
    // A later build that has one still gets its first start.
    assert!(!home.dir.path().join("data").exists());
    Ok(())
}

#[test]
fn a_shell_that_says_nothing_leaves_the_install_to_the_user_until_it_does() -> Result<(), String> {
    let home = Home::new(true);
    let damaged = "Boki’s own copy is damaged. Install Boki again.";
    *SHELL.lock().unwrap() = None;
    let mut app = home.settings()?;
    app.wait_for_within("text:/^Boki couldn’t read your shell settings/", FIRST_RUN)?;
    app.screen().id("hc-install")?;
    assert!(!home.dir.path().join("data").exists());
    drop(app);
    // The one try of its own, here with a copy that cannot be installed.
    says(&[("PATH", "")]);
    let mut app = home.settings()?;
    app.wait_for_within(damaged, FIRST_RUN)?;
    drop((app, home));

    // Unless the user has pressed the button before.
    let home = Home::new(true);
    *SHELL.lock().unwrap() = None;
    let mut app = home.settings()?;
    app.wait_for_within("text:/^Boki couldn’t read your shell settings/", FIRST_RUN)?;
    app.press("id:hc-install")?;
    app.wait_for_within(damaged, FIRST_RUN)?;
    drop(app);
    says(&[("PATH", "")]);
    let mut app = home.settings()?;
    app.wait_for_within("Not installed. Code needs it.", FIRST_RUN)?;
    Ok(())
}

#[test]
fn a_link_to_a_disk_that_is_away_is_not_replaced() -> Result<(), String> {
    let home = Home::new(true);
    let link = home.dir.path().join("home/.local/bin/herdr-core");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("/Volumes/away/herdr-core", &link).unwrap();
    let mut app = home.settings()?;
    app.wait_for_within(
        &format!(
            "The link {} leads to nothing. Connect the disk it is on, or delete the link to install it again.",
            link.display()
        ),
        FIRST_RUN,
    )?;
    assert!(app.screen().id("hc-install").is_err());
    assert!(link.is_symlink());
    Ok(())
}

#[test]
fn code_follows_the_core_that_the_users_terminals_have() -> Result<(), String> {
    let home = Home::new(true);
    let state = home.dir.path().join("state");
    let socket = state.join("herdr-core/default/default.sock");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let _core = Fake::start(&socket, Vec::new());
    says(&[("PATH", ""), ("XDG_STATE_HOME", state.to_str().unwrap())]);
    // While the shell takes its time, Code only says that Boki looks.
    let shell = SHELL.lock().unwrap();
    let mut app = start();
    app.wait_for("id:home-page")?;
    app.press("id:mode-code")?;
    app.wait_for("id:code-setting-up")?;
    app.wait_for("Checking coding terminals and GitHub…")?;
    drop(shell);
    app.wait_for_within("No coding agent is running", FIRST_RUN)?;
    Ok(())
}

/// ADR-0008, point 9. Every core gives out the same addresses.
#[test]
fn what_is_typed_reaches_the_core_that_listed_the_session() -> Result<(), String> {
    let home = Home::new(true);
    let at = |place: &str| home.dir.path().join(place);
    let own = at("home/.local/state/herdr-core/default/default.sock");
    let other = at("other/herdr-core/default/default.sock");
    for socket in [&own, &other] {
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    }
    let talk = |title| vec![terminal("t1", Some("claude-code"), "blocked", title)];
    let first = Fake::start(&own, talk("OldTalk"));
    let second = Fake::start(&other, talk("NewTalk"));
    asks(&mut first.lock());
    asks(&mut second.lock());
    says(&[
        ("PATH", ""),
        ("XDG_STATE_HOME", at("other").to_str().unwrap()),
    ]);
    let mut app = start();
    app.wait_for("id:home-page")?;
    app.press("id:mode-code")?;
    app.wait_for_within("OldTalk", FIRST_RUN)?;

    // The first is not to be found for a while, though its connection holds.
    std::fs::rename(&own, at("aside")).unwrap();
    app.press("id:open-settings")?;
    app.wait_until("a look at the second", FIRST_RUN, |_| second.lock().met > 0)?;
    std::fs::rename(at("aside"), &own).unwrap();
    first.tell(&json!({
        "seq": 2, "type": "title", "terminal": "t1", "data": {"title": "OldTalk, still"},
    }));
    app.press("id:nav-tab-chat")?;
    app.wait_for("OldTalk, still")?;
    app.press("id:code-inbox-row")?;
    app.wait_for_within(ASKS, FIRST_RUN)?;
    app.type_text("label:OldTalk, still", "yes")?;
    app.wait_until("the typing", SOON, |_| {
        first.heard(DATA) == b"yes" || second.heard(DATA) == b"yes"
    })?;
    assert_eq!(first.heard(DATA), b"yes");
    assert!(second.opened().is_empty());

    // Once the first has ended, the second waits for the next start of Boki.
    std::fs::remove_file(&own).unwrap();
    first.lock().away = true;
    first.hang_up();
    app.press("id:open-settings")?;
    app.wait_for_within("Another one is running. Restart Boki to use it.", FIRST_RUN)?;
    assert!(app.screen().id("hc-start").is_err());
    assert!(app.screen().id("hc-install").is_err());
    drop(app);
    let mut app = start();
    app.wait_for("id:home-page")?;
    app.press("id:mode-code")?;
    app.wait_for_within("NewTalk", FIRST_RUN)?;
    Ok(())
}

/// ADR-0008, point 9: the list, the Host with its tasks and the terminals have one core.
#[test]
fn the_list_the_tasks_and_the_terminals_go_to_the_settled_core() -> Result<(), String> {
    const FIRST: &str = "home/.local/state";
    const SECOND: &str = "other";
    let github = CodeFixture::new();
    // What Boki itself was started with comes before the shell, and a core that answers there
    // before one that only the shell knows.
    for (own, shell, settled) in [(Some(SECOND), None, SECOND), (None, Some(SECOND), FIRST)] {
        let home = Home::new(true);
        // The Host keeps its keys in no folder behind a link, as `/tmp` is.
        let root = home.dir.path().canonicalize().unwrap();
        let at = |place: &str| root.join(place);
        let core = |state: &str, id, title| {
            let socket = at(state).join("herdr-core/default/default.sock");
            std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
            let fake = Fake::start(
                &socket,
                vec![terminal("t1", Some("codex"), "blocked", title)],
            );
            fake.lock().id = id;
            fake
        };
        let first = core(FIRST, FIRST, "First talk");
        let second = core(SECOND, SECOND, "Second talk");
        let (used, other, title) = if settled == FIRST {
            (&first, &second, "First talk")
        } else {
            (&second, &first, "Second talk")
        };
        if let Some(state) = own {
            let mut setup = SETUP.lock().unwrap();
            let own = &mut setup.as_mut().unwrap().0.own;
            own.insert("XDG_STATE_HOME".into(), at(state).into());
        }
        let shell = shell.map(|state| at(state).to_str().unwrap().to_owned());
        let shell = shell.iter().map(|state| ("XDG_STATE_HOME", state.as_str()));
        says(&[("PATH", "")].into_iter().chain(shell).collect::<Vec<_>>());

        let mut app = start();
        app.wait_for("id:home-page")?;
        app.press("id:mode-code")?;
        app.wait_for_within(title, FIRST_RUN)?;

        let shop = at("shop");
        std::fs::create_dir(&shop).unwrap();
        git(&shop, &["init", "-q"]);
        github.connect(&shop, "sample/shop");
        std::fs::create_dir(at("host")).unwrap();
        let config = PersonalHostConfig::new(
            at("host"),
            "boki-desktop",
            TenantId::new("tenant-boki").unwrap(),
        )
        .with_runtime_source(RuntimeSource::Disabled)
        .with_code_socket(CORE.lock().unwrap().clone().expect("a window"))
        .with_github_cli(github.gh());
        let project = tokio::runtime::Runtime::new().unwrap().block_on(async {
            let host = open_real_host(config);
            let register = TaskAction::Register {
                folder: shop.to_str().unwrap().into(),
                target: None,
            };
            host.task_command(TaskCommand {
                request: "register".into(),
                action: register,
            })
            .await
            .expect("a project");
            let view = host.tasks(TaskQuery::default()).await.expect("tasks");
            host.shutdown().await;
            view.projects[0].clone()
        });
        assert_eq!(project.core_id.as_deref(), Some(settled));

        app.press("id:code-inbox-row")?;
        app.wait_until("a terminal", FIRST_RUN, |_| {
            !first.opened().is_empty() || !second.opened().is_empty()
        })?;
        assert_eq!(used.opened(), ["t1"]);
        assert!(other.opened().is_empty());
        assert!(other.lock().listeners.is_empty());
    }
    Ok(())
}

/// ADR-0007: the page says what helps with `hc`, and the board what helps with GitHub.
#[test]
fn code_starts_hc_in_place_and_the_board_waits_for_github() -> Result<(), String> {
    let home = Home::new(true);
    program(&home.dir.path().join("home/.local/bin/herdr-core"), "0.0.9");
    let state = home.dir.path().join("home/.local/state/herdr-core/default");
    std::fs::create_dir_all(&state).unwrap();
    let mut app = start();
    app.wait_for("id:home-page")?;
    let access = ACCESS.lock().unwrap().take().unwrap();
    access.send_replace(Some(DependencyError::GhLogin));
    app.press("id:mode-code")?;
    app.wait_for_within("Start your coding terminals to continue.", FIRST_RUN)?;
    app.press("id:hc-start")?;
    app.wait_until("a start", FIRST_RUN, |_| home.asked() == "server status\n")?;
    let _core = Fake::start(&state.join("default.sock"), Vec::new());
    app.wait_for_within("No coding agent is running", FIRST_RUN)?;
    app.press("id:code-board")?;
    app.wait_for("Sign in to GitHub with gh auth login.")?;
    access.send_replace(None);
    app.wait_for("id:task-board")?;
    Ok(())
}

/// The socket file can change hands while the first core still tells its sessions: to another core, or
/// to a new run of the same one.
#[test]
fn a_terminal_of_another_core_at_the_same_socket_is_not_opened() -> Result<(), String> {
    for (core, asked) in [("another", false), ("a", true)] {
        let home = Home::new(true);
        let socket = home
            .dir
            .path()
            .join("home/.local/state/herdr-core/default/default.sock");
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let first = Fake::start(
            &socket,
            vec![terminal("t1", Some("claude-code"), "blocked", "OldTalk")],
        );
        says(&[("PATH", "")]);
        let mut app = start();
        app.wait_for("id:home-page")?;
        app.press("id:mode-code")?;
        app.wait_for_within("OldTalk", FIRST_RUN)?;

        std::fs::remove_file(&socket).unwrap();
        let mut theirs = terminal("t1", Some("claude-code"), "blocked", "NewTalk");
        theirs["created_ms"] = json!(2);
        let second = Fake::start(&socket, vec![theirs]);
        second.lock().id = core;
        app.press("id:code-inbox-row")?;
        app.wait_until("a try to open it", FIRST_RUN, |_| second.lock().met > 0)?;
        app.wait_for("id:code-lost")?;
        app.type_text("label:OldTalk", "yes")?;
        app.wait_until("another try", FIRST_RUN, |_| second.lock().met > 2)?;
        // Only the expected core can see a lookup. An attach would resize the recycled PTY.
        assert_eq!(second.lock().inspected, asked, "{core}");
        assert!(second.opened().is_empty(), "{core}");
        assert_eq!(second.heard(DATA), b"");
        assert!(first.opened().is_empty());
    }
    Ok(())
}

/// A folder on a disk of the network that is away can hold up a look for good.
#[test]
fn a_look_that_does_not_end_leaves_the_user_a_way_on() -> Result<(), String> {
    let home = Home::new(true);
    SETUP.lock().unwrap().as_mut().unwrap().0.patience = Duration::from_millis(300);
    let state = home.dir.path().join("home/.local/state/herdr-core/default");
    std::fs::create_dir_all(&state).unwrap();
    // One is there. Whether it runs is not known, so nothing offers to start it.
    program(&home.dir.path().join("home/.local/bin/herdr-core"), "1");
    let shell = SHELL.lock().unwrap();
    let mut app = start();
    app.wait_for("id:home-page")?;
    app.press("id:mode-code")?;
    app.wait_for_within("Set up coding terminals to use Code.", FIRST_RUN)?;
    assert!(!home.dir.path().join("data").exists());
    // The Host has its answer too: where Boki's own environment leads.
    let mut core = CORE.lock().unwrap().clone().expect("a window");
    let settled = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(async { tokio::time::timeout(SOON, core.settled()).await });
    assert_eq!(settled, Ok(Some(state.join("default.sock"))));
    let _core = Fake::start(&state.join("default.sock"), Vec::new());
    app.press("id:code-retry")?;
    app.wait_for_within("No coding agent is running", FIRST_RUN)?;
    drop(shell);
    Ok(())
}

#[test]
fn another_try_asks_the_shell_once() -> Result<(), String> {
    let _home = Home::new(false);
    let mut app = start();
    app.wait_for("id:home-page")?;
    app.press("id:mode-code")?;
    app.wait_for_within("id:code-retry", FIRST_RUN)?;
    let quiet = Duration::from_secs(1);
    app.wait(quiet)?;
    let before = ASKED.load(Ordering::SeqCst);
    app.press("id:code-retry")?;
    app.wait_until("a look", FIRST_RUN, |_| {
        ASKED.load(Ordering::SeqCst) > before
    })?;
    app.wait(quiet)?;
    assert_eq!(ASKED.load(Ordering::SeqCst), before + 1);
    Ok(())
}

/// ADR-0008, point 3: whatever is here is found, so that nothing is installed in front of it.
#[test]
fn an_hc_is_found_wherever_the_user_keeps_it() {
    let look = |prepare: &dyn Fn(&Path)| {
        let home = Home::new(true);
        let at = home.dir.path().to_owned();
        prepare(&at);
        let setup = SETUP.lock().unwrap().clone().unwrap().0;
        (setup.settle().1, at)
    };
    let found = |place: &str, name: Option<&str>| {
        let (found, at) = look(&|at| {
            program(&at.join(place), "1");
            if let Some(name) = name {
                says(&[("PATH", ""), (name, at.join("own").to_str().unwrap())]);
            }
        });
        assert_eq!(found, Found::Program(at.join(place)));
    };
    for folder in [
        "home/.local/bin",
        "home/.nix-profile/bin",
        "home/.local/share/mise/shims",
        "home/.cargo/bin",
        "home/bin",
        "root/opt/homebrew/bin",
        "root/opt/local/bin",
        "root/usr/local/bin",
        "root/run/current-system/sw/bin",
        "root/nix/var/nix/profiles/default/bin",
        "home/.local/share/herdr-core/current/Contents/MacOS",
        "home/.local/share/herdr-core/active/Herdr Core.app/Contents/MacOS",
        "home/.local/share/herdr-core/Herdr Core.app/Contents/MacOS",
    ] {
        found(&format!("{folder}/herdr-core"), None);
    }
    for name in ["PATH", "HC_INSTALL_DIR"] {
        found("own/herdr-core", Some(name));
    }

    // The `PATH` that Boki itself has, for a shell that says nothing.
    let (own, at) = look(&|at| {
        program(&at.join("own/herdr-core"), "1");
        *SHELL.lock().unwrap() = None;
        let mut setup = SETUP.lock().unwrap();
        let own = &mut setup.as_mut().unwrap().0.own;
        own.insert("PATH".into(), at.join("own").into());
    });
    assert_eq!(own, Found::Program(at.join("own/herdr-core")));

    let link = |place: &'static str, to: &'static str| {
        look(&move |at| {
            let link = at.join(place);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(at.join(to), link).unwrap();
        })
    };
    // The short name alone, as the link that Herdr makes and as somebody else's program.
    let kept = |name: &'static str| {
        look(&move |at| {
            program(&at.join("kept").join(name), "1");
            std::fs::create_dir_all(at.join("home/bin")).unwrap();
            std::os::unix::fs::symlink(at.join("kept").join(name), at.join("home/bin/hc")).unwrap();
        })
        .0
    };
    assert!(matches!(kept("herdr-core"), Found::Program(_)));
    assert_eq!(kept("herbstclient"), Found::Nothing);
    for place in [
        "home/.local/bin/herdr-core",
        "home/bin/hc",
        "root/opt/homebrew/bin/herdr-core",
        "home/.local/share/herdr-core",
        "home/.local/share/herdr-core/current",
    ] {
        let (found, at) = link(place, "away/herdr-core");
        assert_eq!(found, Found::Broken(at.join(place)));
    }

    // A core that answers: where it listens by itself, and where the shell or the core says.
    let state = "home/.local/state/herdr-core/default";
    for (socket, name) in [
        (format!("{state}/default.sock"), None),
        (
            "s/herdr-core/default/default.sock".into(),
            Some("XDG_STATE_HOME"),
        ),
        ("s/herdr-core/default.sock".into(), Some("XDG_RUNTIME_DIR")),
        ("s".into(), Some("HC_SOCKET")),
        ("told.sock".into(), None),
    ] {
        let (found, _) = look(&|at| {
            let path = at.join(&socket);
            for folder in [path.parent().unwrap(), &at.join(state)] {
                std::fs::create_dir_all(folder).unwrap();
            }
            // One that ran before leaves its name behind.
            std::fs::write(
                at.join(state).join("core.lock"),
                at.join("told.sock").to_str().unwrap(),
            )
            .unwrap();
            if let Some(name) = name {
                says(&[("PATH", ""), (name, at.join("s").to_str().unwrap())]);
            }
            Fake::start(&path, Vec::new());
        });
        assert_eq!(found, Found::Running, "{socket}");
    }

    let (found, _) = look(&|_| {});
    assert_eq!(found, Found::Nothing);
    let (found, _) = look(&|_| *SHELL.lock().unwrap() = None);
    assert_eq!(found, Found::Unknown);
}

/// The real thing in a home of its own: no `hc`, the install by itself, a core, and a second start
/// that changes nothing. It installs into `$HOME`, so it runs only by hand, see ADR-0008.
#[test]
#[ignore = "needs HOME and XDG_STATE_HOME under /tmp, and BOKI_HC_APP"]
fn the_bundled_hc_runs_the_terminals() -> Result<(), String> {
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let var = |name| PathBuf::from(std::env::var_os(name).expect(name));
    let (home, state) = (var("HOME"), var("XDG_STATE_HOME"));
    for own in [&home, &state] {
        assert!(own.starts_with("/tmp") || own.starts_with("/private/tmp"));
    }
    assert!(std::env::var_os("HC_SOCKET").is_none());
    let mut setup = Setup::here().expect("a home");
    assert!(setup.settle().0.socket.starts_with(&state));
    setup.copy = Some(var("BOKI_HC_APP"));
    *SETUP.lock().unwrap() = Some((setup, home.join("data")));

    let mut app = start();
    app.wait_for("id:home-page")?;
    app.press("id:mode-code")?;
    app.wait_for("id:code-setting-up")?;
    app.wait_for_within("No coding agent is running", Duration::from_secs(60))?;
    app.press("id:open-settings")?;
    app.wait_for_within("text:/^hc [0-9.]+ · Running$/", SOON)?;
    drop(app);

    let installed = home.join(".local/bin/herdr-core");
    let before = installed.canonicalize().unwrap();
    let mut app = start();
    app.wait_for("id:home-page")?;
    app.press("id:open-settings")?;
    app.wait_for_within("text:/^hc [0-9.]+ · Running$/", SOON)?;
    assert_eq!(installed.canonicalize().unwrap(), before);
    assert_eq!(
        std::fs::read_dir(home.join(".local/share/herdr-core/versions"))
            .unwrap()
            .count(),
        1
    );
    Ok(())
}

#[test]
fn an_offline_restart_can_stop_the_attempt_without_opening_the_board() -> Result<(), String> {
    let mut t = open_with_task(vec![], |_| {}, true);
    t.app.press("id:mode-code")?;
    t.app.wait_for("id:code-board")?;
    t.app.press("id:code-board")?;
    t.app.wait_for("id:code-unavailable")?;
    t.app.wait_for("id:task-stop")?;
    assert!(t.app.screen().id("task-board").is_err());
    t.app.press("id:task-stop")?;
    t.app.wait_for_gone("id:task-stop", SOON)?;
    assert!(t.core.opened().is_empty());
    Ok(())
}

#[test]
fn an_offline_page_stops_all_tasks_that_it_counted() -> Result<(), String> {
    let two = |_: &mut Core| {
        *BOARD.lock().unwrap() = Some(|board| board.second.set(true));
    };
    let mut t = open_with_task(vec![], two, true);
    t.app.press("id:mode-code")?;
    t.app.wait_for("id:code-board")?;
    t.app.press("id:code-board")?;
    t.app.wait_for("Stop 2 active tasks")?;
    t.app.press("id:task-stop")?;
    t.app.wait_for_gone("id:task-stop", SOON)?;
    Ok(())
}

/// ADR-0007: the terminals of this computer need `hc` alone, tasks need GitHub as well.
#[test]
fn without_github_the_sessions_work_and_the_board_tells_why() -> Result<(), String> {
    for (lacks, why) in [
        (
            DependencyError::GhLogin,
            "Sign in to GitHub with gh auth login.",
        ),
        (
            DependencyError::GhOffline,
            "Can’t reach GitHub. Check your connection.",
        ),
    ] {
        let mut t = open(
            vec![terminal("t1", Some("claude-code"), "blocked", "Talk")],
            asks,
        );
        let access = ACCESS.lock().unwrap().take().unwrap();
        // It is there while GitHub is still being checked.
        access.send_replace(Some(DependencyError::Checking));
        t.app.press("id:mode-code")?;
        t.app.wait_for("id:code-inbox-row")?;
        access.send_replace(Some(lacks));
        t.app.wait_for("id:mode-code >> text:1")?;
        t.app.press_key("mod+k")?;
        t.app.type_text("text:Go to…", "Talk")?;
        t.app.press_key("enter")?;
        t.app.wait_for(ASKS)?;
        assert!(t.app.screen().id("task-from-session").is_err());
        t.app.type_text("label:Talk", "yes")?;
        let core = t.core.clone();
        t.app
            .wait_until("the answer", SOON, |_| core.heard(DATA) == b"yes")?;

        t.app.press("id:code-board")?;
        t.app.wait_for(why)?;
        t.app.wait_for("id:code-retry")?;
        assert!(t.app.screen().id("task-new").is_err());
        t.app.press("id:code-back")?;
        t.app.wait_for("id:code-inbox-page")?;
        assert!(!t.app.shows(why));
        // No session waits, which says nothing of the tasks.
        t.core.tell(&status("t1", "working"));
        t.app.wait_for("No session needs you")?;
        t.app.wait_for("id:mode-code >> text:?")?;

        t.app.press("id:code-board")?;
        t.app.wait_for(why)?;
        access.send_replace(None);
        t.app.wait_for("id:task-board")?;
        t.app.wait_for("id:task-new")?;
        t.app.wait_for_gone("id:mode-code >> text:?", SOON)?;
    }
    Ok(())
}

use boki_app::board::CodeWait;
use boki_app::delivery::{
    Aim, Blocked, Change, Delivery, FolderNow, Kind, Outcome as CameOfIt, Place, Preview, Unclear,
    Verdict as Merges,
};
use boki_app::managed::advance::{
    AutoStep, Automation, Before, Ground, Idle, Intent, Need, Next, Waits,
};
use boki_app::managed::{Handover, Leftover, Limit, Merge, Pull, PullWork, Waiting};
use boki_app::tasks::{
    Acceptance, Agent, Allowance, Answer, Basis, Brief, By, Candidate, Carried, Check, Consent,
    Delivered, Entry, Evidence, Fact, Finding, Gap, GitHubBinding, Method, Opinion, Origin,
    Outcome, Project, PullSeen, PullStatus, Record, Repository, ReviewProfile, Reviews, Round,
    Rules, Seat, Sender, Shown, StoredRules, Switch, Task, TaskAction, TaskCommand, TaskDone,
    TaskError, TaskQuery, TaskState, TaskTotals, TaskView, decide,
};

#[derive(Default)]
struct BoardFixture {
    store: BokiStore,
    project: std::cell::RefCell<Option<Project>>,
    tasks: std::cell::RefCell<Vec<Task>>,
    cold: bool,
    active: std::cell::Cell<bool>,
    /// Another task is at work, beside the one of this board.
    second: std::cell::Cell<bool>,
    asked_again: std::cell::Cell<bool>,
    stopping: std::cell::Cell<bool>,
    record: std::cell::RefCell<Vec<Entry>>,
    checking: std::cell::Cell<bool>,
    refused: std::cell::Cell<bool>,
    /// The seat of who is asked, before they read.
    seat: std::cell::RefCell<Option<String>>,
    rules: std::cell::RefCell<Option<Rules>>,
    /// Another version of Boki saved them.
    handover: std::cell::RefCell<Option<Handover>>,
    pull: std::cell::RefCell<Option<PullWork>>,
    /// The branch has moved, and this is what became of the version there.
    on_new_base: std::cell::RefCell<Option<OnNewBase>>,
    moved: std::cell::Cell<bool>,
    rebased: std::cell::RefCell<Option<String>>,
    looked: std::cell::Cell<bool>,
    /// The switch of the project, the pause, and what Boki does by itself.
    automatic: std::cell::Cell<Switch>,
    paused: std::cell::Cell<Switch>,
    /// Why the task waits in the Inbox.
    problem: std::cell::Cell<Option<CodeWait>>,
    /// Whether the Chief hears about the project.
    chief: std::cell::Cell<Switch>,
    /// What Boki may start, whether the task is queued, and what that waits for.
    starts: std::cell::RefCell<Allowance>,
    queued: std::cell::Cell<Switch>,
    before: std::cell::RefCell<Vec<Before>>,
    /// Those who read the rules get no answer.
    is_reading: std::cell::Cell<bool>,
    readers: std::cell::RefCell<Vec<Answer<StoredRules>>>,
    does: std::cell::RefCell<Option<Automation>>,
    waits: std::cell::Cell<bool>,
    /// The ids of the presses that accept or merge.
    pressed: std::cell::RefCell<Vec<String>>,
}

/// Others that wait in the Inbox.
static LIMITED: Mutex<Vec<Waiting>> = Mutex::new(vec![]);

/// Given to the next window that opens.
static BOARD: Mutex<Option<fn(&BoardFixture)>> = Mutex::new(None);

const BASE: &str = "ace123";
const MOVED: &str = "dddddddddddddddddddddddddddddddddddddddd";

fn place() -> Place {
    Place {
        folder: "/work/widgets".into(),
        linked: false,
    }
}

fn delivery(outcome: CameOfIt) -> Delivery {
    Delivery {
        request: "merge-1".into(),
        kind: Kind::LocalFastForward,
        task: "task1".into(),
        acceptance: "accept-1".into(),
        repository: boki_app::delivery::Repository {
            host: "github.com".into(),
            id: 12,
        },
        aim: Aim {
            root: "/work/widgets".into(),
            common_dir: "/work/widgets/.git".into(),
            target: "refs/heads/main".into(),
            expected: BASE.into(),
            candidate: "beef42".into(),
        },
        place: Some(place()),
        checkout: None,
        outcome,
        created_at: 5,
        settled_at: Some(5),
        running: false,
    }
}

/// A version that passed, and what a merge of it would do.
fn to_accept(board: &BoardFixture, verdict: Merges) {
    board.put_up();
    board.rules.borrow_mut().as_mut().unwrap().reviews = Some(Reviews::Waived {
        ground: "Small".into(),
    });
    if let Entry::Candidate(version) = &mut board.record.borrow_mut()[0] {
        version.target = Some("main".into());
    }
    board.tasks.borrow_mut()[0].brief.delivery = Some("main".into());
    let blocked = matches!(verdict, Merges::Blocked(_));
    board.handover.replace(Some(Handover {
        preview: Some(Preview {
            verdict,
            branch: "main".into(),
            now: Some(BASE.into()),
            place: Some(place()),
            change: Some(Change {
                commits: 2,
                files: 3,
                added_lines: 40,
                removed_lines: 5,
                binary_files: 0,
            }),
            skips_hook: false,
            files: blocked.then(|| "export.rs".into()).into_iter().collect(),
            file_count: usize::from(blocked),
        }),
        ..Handover::default()
    }));
}

/// A version that a reviewer let pass, whose branch has moved since.
fn moved(board: &BoardFixture, on_new_base: OnNewBase) {
    board.put_up();
    board.rules.borrow_mut().as_mut().unwrap().carry_reviews = true;
    if let Entry::Candidate(version) = &mut board.record.borrow_mut()[0] {
        version.target = Some("main".into());
    }
    board.tasks.borrow_mut()[0].brief.delivery = Some("main".into());
    board.ask();
    board.answer(Opinion::Passes { remarks: vec![] });
    board.moved.set(true);
    board.on_new_base.replace(Some(on_new_base));
}

impl BoardFixture {
    fn accept(&self) {
        let facts = self.look().basis.facts(None, 10).unwrap();
        self.record.borrow_mut().push(Entry::Accepted(Acceptance {
            candidate: "v1".into(),
            policy: facts.policy.as_ref().unwrap().fingerprint(),
            brief: facts.brief(),
        }));
    }

    /// What GitHub says about the pull request of the version.
    fn pulled(&self, status: PullStatus, gaps: Vec<Gap>) {
        let is_open = status == PullStatus::Open;
        self.pull.replace(Some(PullWork {
            may_merge: is_open && gaps.is_empty(),
            last: Some(Pull {
                repository: Repository {
                    host: "github.com".into(),
                    id: 12,
                },
                full_name: "acme/widgets".into(),
                branch: "boki/task1".into(),
                base: "main".into(),
                acceptance: "accept-1".into(),
                candidate: "v1".into(),
                commit: "beef42".into(),
                placed: Some("beef42".into()),
                pending: None,
                failed: None,
                seen: Some(PullSeen {
                    number: 7,
                    status,
                    head: "beef42".into(),
                    base: "main".into(),
                    method: Method::Squash,
                    gaps,
                    checks: 1,
                    merge_commit: None,
                    at: 5,
                }),
            }),
            ..PullWork::default()
        }));
    }

    fn merged(&self, leftover: Leftover) {
        self.handover.replace(Some(Handover {
            last: Some(delivery(CameOfIt::Delivered {
                folder: FolderNow::Candidate,
                found: false,
            })),
            leftover: Some(leftover),
            ..Handover::default()
        }));
    }

    /// A merge that runs, and then the look at its copy, end between two looks of the page.
    fn go_on(&self) {
        let now = self.handover.borrow().clone().unwrap_or_default();
        if !(now.merging || now.leftover == Some(Leftover::Checking)) {
            return;
        }
        if self.looked.replace(true) {
            self.looked.set(false);
            self.merged(if now.merging {
                Leftover::Checking
            } else {
                Leftover::Removed
            });
        }
    }

    fn saw(&self, look: &Work, merge: &Merge) {
        let preview = look.handover.as_ref().unwrap().preview.as_ref().unwrap();
        assert_eq!(merge.expected, *preview.now.as_ref().unwrap());
        assert_eq!(merge.place, preview.place);
    }

    fn end_check(&self) {
        assert!(self.checking.replace(false));
        let check = self.rules.borrow().as_ref().unwrap().checks[0].clone();
        let fact = Fact::Check {
            check: check.name.clone(),
            definition: check.definition(),
            outcome: Outcome::Unfinished,
        };
        let limits = "It was stopped before it was done.";
        let stopped = evidence(fact, By::Boki, limits);
        self.record.borrow_mut().push(stopped);
    }

    fn stored(&self) -> StoredRules {
        let rules = self.rules.borrow().clone();
        rules.map_or(StoredRules::None, StoredRules::Rules)
    }

    fn look(&self) -> Work {
        let mut record = Record::default();
        let kept = self.record.borrow();
        let entries = kept.iter().zip(0..).map(|(entry, n)| {
            let filed = json!({"request": format!("e{n}"), "input": "", "at": 5, "entry": entry});
            serde_json::from_value(filed).unwrap()
        });
        record.entries = entries.collect();
        let tasks = self.tasks.borrow();
        let basis = Basis {
            task: tasks.iter().find(|t| t.id == "task1").unwrap().clone(),
            project: self.project.borrow().clone().unwrap(),
            rules: self.stored(),
            record,
        };
        let handover = self.handover.borrow().clone();
        let there = handover.as_ref().map(|_| BASE);
        let tip = self.moved.get().then_some(MOVED).or(there);
        let mut facts = basis.facts(tip.map(Into::into), 10);
        let facts = facts.as_mut().unwrap();
        let last = handover.as_ref().and_then(|it| it.last.as_ref());
        let pull = self.pull.borrow().clone();
        let seen = pull.as_ref().and_then(|it| it.last.as_ref()?.seen.as_ref());
        if last.is_some_and(|it| matches!(it.outcome, CameOfIt::Delivered { .. }))
            || seen.is_some_and(|it| it.status == PullStatus::Merged)
        {
            facts.delivered = Delivered::Yes;
        } else if handover.as_ref().is_some_and(|it| it.merging) {
            facts.delivered = Delivered::Unsettled;
        }
        let verdict = decide(&basis.record, facts);
        let checking = self.checking.get().then(|| Checking {
            candidate: "v1".into(),
            check: "Tests".into(),
            since: 1,
        });
        let nothing = Automation {
            on: false,
            has_room: true,
            queued: self.queued.get(),
            starts: self.starts.borrow().clone(),
            before: self.before.borrow().clone(),
            failed: None,
            next: Next::Nothing(Idle::Off),
            begun: vec![],
        };
        Work {
            basis,
            verdict,
            automatic: self.does.borrow().clone().unwrap_or(nothing),
            checks_wait: self.waits.get().then_some(Waits::Turn),
            checking,
            reviewing: None,
            seats_held: self.seat.borrow().iter().cloned().collect(),
            checks_refused: None,
            unkept: None,
            unkept_reviews: vec![],
            handover,
            pull,
            on_new_base: self.on_new_base.borrow().clone(),
            rebased: self.rebased.borrow().clone(),
        }
    }

    /// A version that only lacks a review.
    fn put_up(&self) {
        let check = Check {
            name: "Tests".into(),
            command: "make test".into(),
            limit_s: 60,
        };
        self.rules.replace(Some(Rules {
            checks: vec![check.clone()],
            reviews: Some(Reviews::Needed {
                count: 1,
                other_model: false,
            }),
            ..Rules::default()
        }));
        self.project
            .replace(Some(verified("/tmp/widgets", None, None)));
        let brief = Brief {
            title: "Export dates".into(),
            ..Brief::default()
        };
        self.tasks
            .replace(vec![new_task("test-project".into(), brief)]);
        let passed = Fact::Check {
            check: check.name.clone(),
            definition: check.definition(),
            outcome: Outcome::Passed,
        };
        self.record
            .replace(vec![first_version(), evidence(passed, By::Boki, "")]);
    }

    fn ask(&self) {
        let work = self.look();
        let facts = work.basis.facts(None, 10).unwrap();
        let seat = format!("seat{}", self.record.borrow().len());
        self.record.borrow_mut().push(Entry::Asked(Round {
            candidate: "v1".into(),
            since: None,
            policy: facts.policy.as_ref().unwrap().fingerprint(),
            incremental_policy: None,
            brief: facts.brief(),
            count: 1,
            other_model: false,
            seats: vec![Seat {
                id: seat.clone(),
                reviewer: format!("{REVIEWER}1"),
                model: None,
                input: "all".into(),
            }],
        }));
        self.seat.replace(Some(seat));
    }

    fn answer(&self, opinion: Opinion) {
        let review = self.seat.take().unwrap();
        let by = match opinion {
            Opinion::Ended => By::Boki,
            _ => By::Agent(Agent {
                id: format!("{REVIEWER}1"),
                run: review.clone(),
                model: None,
            }),
        };
        let fact = Fact::Review {
            review,
            full_input: opinion != Opinion::Ended,
            opinion,
        };
        let limits = "The reviewer had no tools. Files that didn’t change and the output of the checks were not given.";
        self.record.borrow_mut().push(evidence(fact, by, limits));
    }
}

fn first_version() -> Entry {
    Entry::Candidate(Candidate {
        id: "v1".into(),
        repository: Repository {
            host: "github.com".into(),
            id: 12,
        },
        base: BASE.into(),
        commit: "beef42".into(),
        target: None,
        implementers: vec![],
        limits: String::new(),
        origin: Origin::Run,
    })
}

fn evidence(fact: Fact, by: By, limits: &str) -> Entry {
    Entry::Evidence(Evidence {
        candidate: "v1".into(),
        fact,
        by,
        covers: "make test".into(),
        limits: limits.into(),
        at: 5,
        artifact: "/work/output.log".into(),
    })
}

fn new_task(project: String, brief: Brief) -> Task {
    Task {
        id: "task1".into(),
        project,
        brief,
        source: None,
        parent: None,
        dependencies: Default::default(),
        order: 1,
        state: TaskState::Todo,
        pause_reason: String::new(),
        created_at: 1,
        updated_at: 1,
        revision: 1,
    }
}

fn verified(folder: &str, remote: Option<String>, target: Option<String>) -> Project {
    Project {
        id: "test-project".into(),
        common_dir: format!("{folder}/.git"),
        core_id: Some("fixture".into()),
        root: folder.into(),
        binding: Some(GitHubBinding {
            host: "github.com".into(),
            account_id: 1,
            repository_id: 12,
            full_name: "smith/widgets".into(),
            remote: remote.unwrap_or_else(|| "origin".into()),
            base_sha: BASE.into(),
        }),
        target: Some(target.unwrap_or_else(|| "main".into())),
        created_at: 1,
        revision: 1,
    }
}

impl boki_app::store::StoreBackend for BoardFixture {
    fn review_recovery(&self, action: ReviewRecovery, answer: Answer<Option<ReviewHandle>>) {
        let current = self.seat.borrow().as_ref().map(|_| ReviewHandle {
            task: "task1".into(),
            batch: uuid::Uuid::nil(),
        });
        let value = match action {
            ReviewRecovery::Current => current,
            ReviewRecovery::Stop(handle) => {
                assert_eq!(current, Some(handle));
                self.answer(Opinion::Ended);
                None
            }
        };
        let _ = answer.send(Ok(value));
    }

    fn waiting_code_tasks(&self, answer: Answer<Vec<Waiting>>) {
        let task = self.tasks.borrow().first().cloned();
        let all = self.problem.get().zip(task).map(|(why, task)| Waiting {
            root: "/tmp/widgets".into(),
            task,
            why,
            limit: None,
        });
        let limited = LIMITED.lock().unwrap().clone();
        let _ = answer.send(Ok(all.into_iter().chain(limited).collect()));
    }

    fn may_begin(&self, answer: Answer<Option<Switch>>) {
        let pause = self.paused.get();
        let is_on = !pause.on && (self.automatic.get().on || self.starts.borrow().left > 0);
        let _ = answer.send(Ok(is_on.then_some(pause)));
    }

    fn active_code_tasks(&self, answer: Answer<Vec<(String, u64, u64)>>) {
        // A run that was asked to stop has done so by the second look.
        if self.stopping.get() && self.asked_again.replace(true) {
            self.stopping.set(false);
            self.active.set(false);
        }
        let first = self.active.get().then(|| ("task1".into(), 1, 7));
        let second = self.second.get().then(|| ("task2".into(), 3, 9));
        let _ = answer.send(Ok(first.into_iter().chain(second).collect()));
    }

    fn tasks(&self, query: TaskQuery, answer: Answer<TaskView>) {
        assert!(!self.cold, "recovery must not read the board");
        let projects: Vec<_> = self.project.borrow().iter().cloned().collect();
        let tasks: Vec<_> = self
            .tasks
            .borrow()
            .iter()
            .filter(|t| query.project.as_ref().is_none_or(|id| t.project == *id))
            .take(query.limit)
            .cloned()
            .collect();
        let totals = TaskTotals {
            todo: tasks.len(),
            ..Default::default()
        };
        let switches = projects
            .iter()
            .map(|it: &Project| (it.id.clone(), self.automatic.get()));
        let automatic = switches.collect();
        let phases = self
            .active
            .get()
            .then(|| {
                (
                    "task1".into(),
                    if self.stopping.get() {
                        Phase::Stopping
                    } else {
                        Phase::Running
                    },
                )
            })
            .into_iter()
            .collect();
        let _ = answer.send(Ok(TaskView {
            starts: projects
                .iter()
                .map(|it| (it.id.clone(), self.starts.borrow().clone()))
                .collect(),
            queued: if self.queued.get().on {
                ["task1".into()].into()
            } else {
                Default::default()
            },
            automatic,
            pause: self.paused.get(),
            chief: projects
                .iter()
                .map(|it| (it.id.clone(), self.chief.get()))
                .collect(),
            stages: if self
                .record
                .borrow()
                .iter()
                .any(|e| matches!(e,Entry::Evidence(shot) if shot.fact==Fact::Screenshot))
            {
                std::collections::BTreeMap::from([(
                    "task1".into(),
                    boki_app::tasks::Stage::ToAccept,
                )])
            } else {
                Default::default()
            },
            active: (self.active.get().then(|| ("task1".into(), 1, 7)))
                .into_iter()
                .collect(),
            approval_owners: self
                .active
                .get()
                .then(|| {
                    self.tasks
                        .borrow()
                        .iter()
                        .find(|task| task.id == "task1")
                        .cloned()
                })
                .flatten()
                .into_iter()
                .flat_map(|task| {
                    [
                        ("code-123", "attempt-1"),
                        ("code-old", "replacement-attempt"),
                    ]
                    .map(|(thread, attempt)| {
                        (
                            thread.into(),
                            boki_app::tasks::ApprovalOwner {
                                identity: 0,
                                task: task.clone(),
                                attempt: attempt.into(),
                            },
                        )
                    })
                })
                .collect(),
            phases,
            projects,
            tasks,
            projects_needing_verification: Default::default(),
            next: None,
            totals,
            newer_projects: vec![],
            newer_tasks: vec![],
            other_runs: vec![],
        }));
    }

    fn manage(&self, id: String, revision: u64, action: Action, answer: Answer<Option<Report>>) {
        if id == "task2" {
            assert_eq!(revision, 3);
            assert_eq!(action, Action::Stop(9));
            self.second.set(false);
            let _ = answer.send(Ok(None));
            return;
        }
        assert_eq!((id.as_str(), revision), ("task1", 1));
        let phase = match action {
            Action::Inspect if self.stopping.get() => {
                self.stopping.set(false);
                self.active.set(false);
                self.store.update(|state| state.pending_approvals.clear());
                Phase::Stopped
            }
            Action::Inspect if self.active.get() => Phase::Running,
            Action::Collect(_) => panic!("nothing is held"),
            Action::Inspect if self.moved.get() => Phase::Ended,
            Action::Inspect => {
                let _ = answer.send(Ok(None));
                return;
            }
            Action::Start => {
                assert!(!self.active.replace(true));
                self.store.update(|state| {
                    let id = SharedString::from("code-123");
                    let turn = TurnId::new("turn-1");
                    state.threads.push(ThreadSummary {
                        id: id.clone(),
                        title: "Test task".into(),
                        subtitle: SharedString::default(),
                        kind: ThreadKind::Task,
                        status: ThreadStatus::NeedsYou,
                        needs_you_reason: Some(NeedsYouReason::ToolApproval),
                        review_seq: 0,
                        unread: false,
                        active_turn_id: Some(turn.clone()),
                        runtime_label: "pi".into(),
                        tool_gate_supported: true,
                    });
                    state.pending_approvals.insert(
                        id,
                        PendingApproval {
                            approval_id: "approval-1".into(),
                            attempt_id: "attempt-1".into(),
                            turn_id: turn,
                            tier: ApprovalTier::ToolGate,
                            reason: NeedsYouReason::ToolApproval,
                            actor: "Pi".into(),
                            target: "Write tests".into(),
                            impact: "Update the working copy".into(),
                            tool_name: Some("write".into()),
                            allow_always_on_desktop: false,
                            choices: vec![
                                ApprovalChoice {
                                    id: "approve-once".into(),
                                    label: "Allow".into(),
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
                        },
                    );
                });
                Phase::Running
            }
            Action::Stop(generation) => {
                assert_eq!(generation, 7);
                assert!(self.active.get());
                if self.cold {
                    self.stopping.set(true);
                    Phase::Stopping
                } else {
                    self.active.set(false);
                    self.store.update(|state| state.pending_approvals.clear());
                    Phase::Stopped
                }
            }
            Action::Retry(generation) => {
                assert_eq!(generation, 7);
                assert!(!self.active.get());
                let mut record = self.record.borrow_mut();
                if record.is_empty() {
                    record.push(first_version());
                }
                Phase::Ended
            }
        };
        let _ = answer.send(Ok(Some(Report {
            generation: if phase == Phase::Ended { 8 } else { 7 },
            phase,
            summary: format!("Fixture {phase:?}"),
            checkout: "/work/fixture".into(),
            base: "ace123".into(),
            diff: if self.moved.get() {
                "+as the run left it"
            } else {
                ""
            }
            .into(),
            terminal: Some("t23".into()),
            thread: "code-123".into(),
        })));
    }

    fn work(&self, id: String, action: WorkAction, answer: Answer<Work>) {
        assert_eq!(id, "task1");
        match action {
            WorkAction::Look => self.go_on(),
            WorkAction::AskReviews { candidate } => {
                assert_eq!(candidate, "v1");
                // Whoever is asked again answers before anybody looks.
                let again = self
                    .record
                    .borrow()
                    .iter()
                    .any(|it| matches!(it, Entry::Asked(_)));
                self.ask();
                if again {
                    let finding = Finding {
                        problem: "It loses the time zone.".into(),
                        advice: "Store the offset.".into(),
                        evidence: "src/export.rs:14".into(),
                    };
                    self.answer(Opinion::Blocks {
                        findings: vec![finding],
                    });
                }
            }
            WorkAction::StopReviews => self.answer(Opinion::Ended),
            WorkAction::Rebase { candidate } => {
                assert_eq!(candidate, "v1");
                self.on_new_base.take();
                self.rebased.replace(Some("+as it is on main".into()));
                let Entry::Candidate(first) = self.record.borrow()[0].clone() else {
                    panic!("the version is the first entry");
                };
                self.record.borrow_mut().push(Entry::Candidate(Candidate {
                    id: "v2".into(),
                    base: MOVED.into(),
                    commit: "cafe42".into(),
                    implementers: vec![By::Boki],
                    origin: Origin::Rebase {
                        of: candidate,
                        carried: Some(Carried {
                            patch: "same".into(),
                            reviews: vec!["e3".into()],
                        }),
                    },
                    ..first
                }));
            }
            WorkAction::RunChecks { candidate } => {
                assert_eq!(candidate, "v1");
                self.checking.set(true);
            }
            WorkAction::StopChecks => self.end_check(),
            WorkAction::SendBack {
                candidate,
                reason,
                seen,
                ..
            } => {
                let mut entries = self.record.borrow().clone().into_iter();
                // Only what the user wrote. The findings that were offered are not their words.
                let again = self.refused.replace(true);
                let expected = match entries.any(|it| matches!(it, Entry::Asked(_))) {
                    true if again => "Test it too",
                    true => "",
                    false => "Finish them",
                };
                assert_eq!(reason, expected);
                if expected.is_empty() {
                    let _ = answer.send(Err(TaskError::Stale));
                    return;
                }
                if self.checking.get() {
                    // It ended just now, and nobody but the page can find that out.
                    self.end_check();
                    let _ = answer.send(Err(TaskError::Stale));
                    return;
                }
                assert_eq!(seen, self.look().seen());
                self.record.borrow_mut().push(Entry::SentBack {
                    candidate,
                    reason,
                    by: Sender::User,
                });
            }
            WorkAction::Accept {
                request,
                shown,
                merge,
                ..
            } => {
                let look = self.look();
                assert_eq!(shown, look.shown());
                let merge = merge.expect("one press for both");
                self.saw(&look, &merge);
                self.pressed.borrow_mut().extend([request, merge.request]);
                self.accept();
                let why = "Accepted, but not merged. Something changed since this was accepted. \
                           Check it, then try again.";
                let _ = answer.send(Err(TaskError::Execution(why.into())));
                return;
            }
            WorkAction::Merge { merge, .. } => {
                self.saw(&self.look(), &merge);
                self.pressed.borrow_mut().push(merge.request);
                let pressed = self.pressed.borrow();
                let ids: std::collections::BTreeSet<_> = pressed.iter().collect();
                assert_eq!(ids.len(), 3, "every press has an id of its own");
                self.merged(Leftover::Removed);
            }
            WorkAction::OpenPull { words, .. } => {
                let said = (&*words.title, &*words.body);
                assert_eq!(said, ("Export dates", "Dates keep their zone"));
                let names = vec!["Tests on GitHub".into()];
                self.pulled(PullStatus::Open, vec![Gap::ChecksPending { names }]);
            }
            WorkAction::CheckPull => self.pulled(PullStatus::Open, vec![]),
            WorkAction::MergePull { number, method, .. } => {
                assert_eq!((number, method), (7, Method::Squash));
                self.pulled(PullStatus::Merged, vec![]);
            }
            WorkAction::Settle { request } => self.pressed.borrow_mut().push(request),
            WorkAction::GiveUp { request } => {
                assert_eq!(*self.pressed.borrow(), ["merge-1"], "only looked at so far");
                assert_eq!(request, "merge-1");
                self.handover.replace(Some(Handover {
                    last: Some(delivery(CameOfIt::Closed {
                        why: Unclear::Locked,
                    })),
                    ..Handover::default()
                }));
            }
            _ => panic!("the owner did not press this"),
        }
        let _ = answer.send(Ok(self.look()));
    }

    fn screenshot(
        &self,
        task: String,
        evidence: Option<String>,
        original: bool,
        answer: Answer<Option<boki_app::managed::Picture>>,
    ) {
        assert_eq!(task, "task1");
        if original {
            assert_eq!(evidence.as_deref(), Some("picture"));
        }
        let _ = answer.send(Ok(Some(boki_app::managed::Picture {
            evidence: "picture".into(),
            commit: "c".repeat(40),
            width: 2,
            height: 1,
            rgba: vec![255; 8].into(),
        })));
    }

    fn check_output(&self, task: String, evidence: String, answer: Answer<String>) {
        assert_eq!(task, "task1");
        let _ = answer.send(Ok(match evidence.as_str() {
            "e1" => "half of the tests".into(),
            _ => "all that was said".into(),
        }));
    }

    fn project_rules(&self, project: String, answer: Answer<StoredRules>) {
        assert_eq!(project, "test-project");
        if self.is_reading.get() {
            self.readers.borrow_mut().push(answer);
            return;
        }
        let _ = answer.send(Ok(self.stored()));
    }

    fn search_code_tasks(&self, answer: Answer<Vec<boki_app::tasks::TaskSearchItem>>) {
        let _ = answer.send(Ok(self
            .tasks
            .borrow()
            .iter()
            .map(|task| boki_app::tasks::TaskSearchItem {
                id: task.id.clone(),
                title: task.brief.title.clone(),
                project: "smith/widgets".into(),
            })
            .collect()));
    }

    fn project_remotes(&self, folder: String, answer: Answer<Vec<String>>) {
        let list = if folder == "/tmp/fork" {
            vec!["origin".into(), "upstream".into()]
        } else {
            vec!["origin".into()]
        };
        let _ = answer.send(Ok(list));
    }

    fn preview_project(
        &self,
        folder: String,
        remote: Option<String>,
        target: Option<String>,
        answer: Answer<Project>,
    ) {
        let _ = answer.send(Ok(verified(&folder, remote, target)));
    }

    fn task_command(&self, command: TaskCommand, answer: Answer<TaskDone>) {
        let mut done = 1;
        let mut switch = |cell: &std::cell::Cell<Switch>, seen: u64, on: bool| {
            assert_eq!(cell.get().revision, seen);
            done = seen + 1;
            cell.set(Switch { on, revision: done });
        };
        let id = match command.action {
            TaskAction::Confirm { project } => {
                let id = project.id.clone();
                self.project.replace(Some(project));
                id
            }
            TaskAction::Create {
                project,
                brief,
                source,
                parent,
            } => {
                assert!(
                    source.is_none(),
                    "an external terminal must have no persistent session reference"
                );
                assert_eq!((project.as_str(), &parent), ("test-project", &None));
                self.tasks.borrow_mut().push(new_task(project, brief));
                "task1".into()
            }
            TaskAction::Rules {
                project,
                revision,
                rules,
            } => {
                assert_eq!(revision, self.stored().revision());
                self.rules.replace(Some(Rules {
                    revision: 1,
                    ..rules
                }));
                project
            }
            TaskAction::Automatic {
                project,
                revision,
                on,
            } => {
                // What the page showed: the project as it was confirmed, and the rules of it.
                let rules = self.rules.borrow().as_ref().map_or(0, |it| it.revision);
                let shown = Consent { project: 1, rules };
                assert!(on.is_none_or(|on| on == shown), "{on:?}");
                switch(&self.automatic, revision, on.is_some());
                project
            }
            TaskAction::TellChief {
                project,
                revision,
                on,
            } => {
                assert!(on.is_none_or(|shown| shown == 1), "{on:?}");
                switch(&self.chief, revision, on.is_some());
                project
            }
            TaskAction::PauseAll { revision, on } => {
                switch(&self.paused, revision, on);
                "all".into()
            }
            TaskAction::AllowStarts {
                project,
                revision,
                allow,
            } => {
                let allow = allow.expect("the test only allows some");
                assert_eq!((revision, allow.project), (0, 1));
                self.starts.replace(Allowance {
                    left: allow.count,
                    service: Some(allow.service),
                    fixes: allow.fixes,
                    revision: 1,
                });
                project
            }
            TaskAction::Queue { task, revision, on } => {
                assert!(
                    on.is_none_or(|on| on
                        == Shown {
                            task: 1,
                            project: 1,
                            run: 0
                        }),
                    "{on:?}"
                );
                switch(&self.queued, revision, on.is_some());
                task
            }
            _ => panic!("the owner did not request this command"),
        };
        let _ = answer.send(Ok(TaskDone {
            id,
            revision: done,
            created: true,
        }));
    }
}

#[test]
fn each_cross_model_seat_requires_an_explicit_distinct_profile() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            board.put_up();
            board.rules.borrow_mut().as_mut().unwrap().reviews = Some(Reviews::Needed {
                count: 2,
                other_model: true,
            });
            board.store.update(|state| {
                for name in ["First", "Second"] {
                    state.providers.push(boki_app::store::ProviderRecord {
                        profile_hash: format!("fixture-{name}").into(),
                        id: name.into(),
                        name: name.into(),
                        model: "alias".into(),
                        protocol: "openai-chat".into(),
                        base_url: "http://localhost".into(),
                        enabled: true,
                        key_state: boki_app::store::ProviderKeyState::Stored,
                        answer_limit: None,
                    });
                }
            });
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.wait_for("id:task-open")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("id:task-rules-change")?;
    t.app.press("id:task-rules-change")?;
    t.app.wait_for("id:review-profile-2")?;
    assert!(!t.app.screen().enabled("id:rules-save")?);
    t.app.press("id:review-profile-2")?;
    t.app.press("text:Second · alias")?;
    assert!(!t.app.screen().enabled("id:rules-save")?);
    t.app.press("id:review-profile-1")?;
    t.app.press("text:First · alias")?;
    assert!(t.app.screen().enabled("id:rules-save")?);
    t.app.press("id:rules-save")?;
    t.app.wait_for("id:task-rules-change")?;
    t.app.press("id:task-rules-change")?;
    t.app.wait_for("First · alias")?;
    t.app.wait_for("Second · alias")?;
    Ok(())
}

#[test]
fn a_fork_requires_an_explicit_remote_choice() -> Result<(), String> {
    let mut t = open(vec![], |_| {});
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.wait_for("id:task-board")?;
    t.app.press("id:project-add")?;
    t.app.type_text("id:project-folder", "/tmp/fork")?;
    t.app.press("id:project-verify")?;
    t.app.wait_for("id:project-remote")?;
    assert!(t.app.screen().id("project-confirm").is_err());
    t.app.press("id:project-remote")?;
    t.app.press("text:upstream")?;
    t.app.press("id:project-verify")?;
    t.app.wait_for("upstream · main · ace123")?;
    assert!(t.app.screen().enabled("id:project-confirm")?);
    Ok(())
}

#[test]
fn code_search_opens_a_task_beyond_the_first_board_page() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            board.put_up();
            let newer = (0..30).map(|n| Task {
                id: format!("newer{n}"),
                ..new_task("test-project".into(), Brief::default())
            });
            board.tasks.borrow_mut().splice(0..0, newer);
        });
    });
    t.enter_code()?;
    t.app.press_key("mod+k")?;
    t.app.wait_for("id:desktop-quick-dialog")?;
    t.app.type_text("text:Go to…", "Export dates")?;
    t.app.wait_for("Export dates · smith/widgets")?;
    t.app.press_key("enter")?;
    t.app.wait_for("id:task-detail >> text:Export dates")?;
    Ok(())
}

#[test]
fn a_session_becomes_a_task_only_after_the_owner_confirms_a_project() -> Result<(), String> {
    let mut t = open(
        vec![terminal("t1", Some("codex"), "working", "Export dates")],
        |_| {},
    );
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.wait_for("id:task-board")?;
    assert!(t.app.screen().id("task-open").is_err());
    t.app.press("id:code-session")?;
    t.app.press("id:task-from-session")?;
    t.app.wait_for("id:task-draft")?;
    t.app.press("id:project-add")?;
    t.app.type_text("id:project-folder", "/tmp/widgets")?;
    t.app.press("id:project-verify")?;
    t.app.wait_for("github.com/smith/widgets · #12")?;
    t.app.press("id:project-confirm")?;
    t.app.wait_for("id:task-draft")?;
    t.app.press("id:task-save")?;
    t.app.wait_for("id:task-open")?;
    t.app
        .wait_for("1 to do · 0 working · 0 awaiting review · 0 done · 0 paused · 0 cancelled")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("id:task-start")?;
    t.app.press("id:task-start")?;
    t.app.wait_for("Fixture Running")?;
    t.app.wait_for("id:side-approval-bar")?;
    assert!(t.app.screen().enabled("id:side-approve-once")?);
    assert!(t.app.screen().enabled("id:side-approve-reject")?);
    t.app.wait_for("id:task-pause")?;
    assert!(t.app.screen().id("task-edit").is_err());
    let access = ACCESS.lock().unwrap().take().unwrap();
    access.send_replace(Some(DependencyError::GhOffline));
    t.app.wait_for("id:code-unavailable")?;
    assert!(t.app.screen().id("side-approve-once").is_err());
    t.app.press("id:task-stop")?;
    t.app.wait_for_gone("id:task-stop", SOON)?;
    access.send_replace(None);
    t.app.wait_for("Fixture Stopped")?;
    t.app.press("id:task-start")?;
    t.app.wait_for("Fixture Ended")?;
    assert!(t.core.heard(DATA).is_empty());

    // There is a version, and nobody has said what the project asks for.
    t.app.wait_for("Set what this project asks of a change.")?;
    for step in ["id:task-start", "id:task-checks-run"] {
        assert!(!t.app.screen().matches(step)?, "{step}");
    }
    t.app.press("id:task-rules")?;
    t.app.wait_for("id:rules-rights")?;
    t.app.press("id:rules-add")?;
    t.app.type_text("id:rules-name", "Tests")?;
    assert!(!t.app.screen().enabled("id:rules-save")?);
    t.app.type_text("id:rules-command", "make test")?;
    assert!(t.app.screen().enabled("id:rules-save")?);
    t.app.press("id:rules-save")?;

    // Back at the task there is something to run. Only the verdict offers a step.
    t.app.wait_for("Not run yet")?;
    t.app.wait_for("Say how many reviews the project needs.")?;
    t.app.press("id:task-checks-run")?;
    t.app.press("id:task-checks-stop")?;
    t.app.wait_for("id:check-open")?;
    t.app.press("id:check-open")?;
    t.app.wait_for("half of the tests")?;
    t.app.wait_for("make test")?;
    t.app.wait_for("It was stopped before it was done.")?;

    // A refused step leaves the page neither behind nor without what the user wrote.
    t.app.press("id:check-open")?;
    t.app.press("id:task-checks-run")?;
    t.app.wait_for("id:task-checks-stop")?;
    t.app.press("id:task-send-back")?;
    t.app.type_text("id:send-back-reason", "Finish them")?;
    t.app.press("id:send-back-confirm")?;
    let refused = "This task has changed since you opened it. Check it, then try again.";
    t.app.wait_for(refused)?;
    t.app.wait_for("id:task-checks-run")?;
    assert!(t.app.shows(refused));
    t.app.press("id:task-send-back")?;
    t.app.press("id:send-back-confirm")?;
    t.app.wait_for("id:task-start")?;
    t.app.wait_for("No version to check yet")?;
    assert!(!t.app.shows(refused));
    assert!(!t.app.screen().matches("id:task-send-back")?);
    // What it had shows on, and says why it doesn't count.
    t.app.wait_for("No longer counts")?;
    Ok(())
}

#[test]
fn one_press_accepts_and_merges_and_what_failed_can_be_done_again() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| to_accept(board, Merges::Ready));
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("Accept and merge into main")?;
    t.app.wait_for("Accept only")?;
    t.app.wait_for("Commits: 2 · files: 3 · lines: +40 −5")?;
    t.app
        .wait_for("Changes files in /work/widgets, where main is checked out")?;

    // The acceptance is kept. Why it wasn't merged stays on the page, with a way on.
    t.app.press("id:task-accept-merge")?;
    t.app.wait_for("Merge into main")?;
    t.app
        .wait_for("Accepted, but not merged. Something changed since this was accepted. Check it, then try again.")?;
    for gone in ["id:task-accept-merge", "id:task-accept"] {
        assert!(!t.app.screen().matches(gone)?, "{gone}");
    }

    t.app.press("id:task-merge")?;
    t.app.wait_for("Merged into local main")?;
    t.app.wait_for("The working copy was removed")?;
    let screen = t.app.screen();
    assert!(screen.matches("text:/Nothing was pushed to GitHub/")?);
    for gone in [
        "id:task-merge",
        "id:task-send-back",
        "text:/Accepted, but not merged/",
    ] {
        assert!(!screen.matches(gone)?, "{gone}");
    }
    Ok(())
}

#[test]
fn a_pull_request_takes_one_press_to_open_and_another_to_merge() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            to_accept(board, Merges::Ready);
            board.tasks.borrow_mut()[0].brief.goal = "Dates keep their zone".into();
            board.accept();
            board.handover.replace(Some(Handover::default()));
            board.pull.replace(Some(PullWork {
                may_open: true,
                ..PullWork::default()
            }));
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.press("id:task-pull-open")?;
    // Who will see it is said before anything is sent.
    t.app.wait_for("Boki pushes this version to a branch of its own in smith/widgets and opens a pull request into main. Everyone who can read the repository sees the change and these words.")?;
    t.app.press("id:pull-request-confirm")?;
    t.app.wait_for("Pull request #7 into main")?;
    t.app
        .wait_for("Checks are still running: Tests on GitHub")?;
    for early in ["id:task-pull-merge", "id:task-pull-open"] {
        assert!(!t.app.screen().matches(early)?, "{early}");
    }

    t.app.press("id:task-pull-check")?;
    t.app.wait_for("Nothing is in the way on GitHub")?;
    t.app.wait_for("Squash into main on GitHub")?;
    t.app.press("id:task-pull-merge")?;
    t.app.wait_for("GitHub merged #7 into main")?;
    assert!(!t.app.screen().matches("id:task-pull-merge")?);
    Ok(())
}

#[test]
fn a_merge_that_runs_is_followed_until_its_copy_is_gone() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            to_accept(board, Merges::Ready);
            board.accept();
            board.handover.replace(Some(Handover {
                merging: true,
                ..Handover::default()
            }));
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("Merging into main…")?;
    for gone in ["id:task-merge", "id:task-send-back"] {
        assert!(!t.app.screen().matches(gone)?, "{gone}");
    }
    // Nobody presses anything.
    t.app.wait_for("Merged into local main")?;
    t.app.wait_for("The working copy was removed")?;
    Ok(())
}

#[test]
fn a_version_that_cant_be_merged_can_still_be_accepted() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| to_accept(board, Merges::Blocked(Blocked::Dirty)));
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("Can’t be merged into main yet")?;
    t.app
        .wait_for("That folder has changes that aren’t committed. Commit or stash them first.")?;
    t.app.wait_for("export.rs")?;
    let screen = t.app.screen();
    assert!(screen.enabled("id:task-accept")?);
    assert!(!screen.matches("id:task-accept-merge")?);
    Ok(())
}

#[test]
fn an_unknown_merge_is_looked_at_again_or_given_up_only_after_a_yes() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            to_accept(board, Merges::Ready);
            board.accept();
            board.handover.replace(Some(Handover {
                last: Some(delivery(CameOfIt::Unknown {
                    why: Unclear::Locked,
                })),
                ..Handover::default()
            }));
        });
    });
    t.app.answer_dialogs_myself();
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("Unclear if main has it")?;
    t.app.wait_for("Accepted, merge not settled")?;
    t.app.press("id:task-merge-settle")?;
    t.app.press("id:task-merge-give-up")?;
    assert_eq!(
        t.app.pending_dialog().unwrap().title.as_deref(),
        Some("Stop looking?")
    );
    t.app.answer_dialog(DialogAnswer::Press("Cancel".into()))?;
    assert!(t.app.pending_dialog().is_none());
    t.app.wait_for("Unclear if main has it")?;
    t.app.press("id:task-merge-give-up")?;
    t.app
        .answer_dialog(DialogAnswer::Press("Stop looking".into()))?;
    t.app
        .wait_for("You stopped looking at an earlier merge into main")?;
    assert!(!t.app.screen().matches("id:task-merge-give-up")?);
    Ok(())
}

#[test]
fn an_earlier_merge_names_its_own_branch_and_only_what_boki_knows() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            to_accept(board, Merges::Ready);
            // The task goes into `main` by now.
            let mut last = delivery(CameOfIt::Delivered {
                folder: FolderNow::Candidate,
                found: true,
            });
            last.aim.target = "refs/heads/release/2".into();
            board.handover.replace(Some(Handover {
                last: Some(last),
                leftover: Some(Leftover::Kept {
                    folder: "/work/copy".into(),
                    reasons: vec![],
                }),
                ..Handover::default()
            }));
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("Found in local release/2")?;
    let screen = t.app.screen();
    assert!(screen.matches("text:/Boki pushed nothing to GitHub/")?);
    assert!(!screen.matches("text:/Nothing was pushed/")?);
    // Git didn't remove the copy, and there is nothing in it that explains it.
    assert!(screen.matches("text:/Nothing in it would be lost/")?);
    Ok(())
}

#[test]
fn a_version_that_is_there_in_part_says_so() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            to_accept(board, Merges::UpToDate);
            board.accept();
            board.handover.borrow_mut().as_mut().unwrap().changed_later = true;
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("Mark as merged")?;
    t.app
        .wait_for("text:/A part of it was changed there later/")?;
    Ok(())
}

#[test]
fn an_offline_review_can_be_stopped_after_leaving_its_page() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(BoardFixture::put_up)
    });
    let access = ACCESS.lock().unwrap().take().unwrap();
    t.app.press("id:mode-code")?;
    t.app.wait_for("id:code-board")?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.press("id:task-reviews-ask")?;
    t.app.wait_for("id:task-reviews-stop")?;
    t.app.press("id:board-back")?;
    t.app.wait_for("id:task-open")?;
    access.send_replace(Some(DependencyError::GhOffline));
    t.app.wait_for("id:code-stop-reviews")?;
    assert!(t.app.screen().id("task-board").is_err());
    assert!(!t.app.shows("Export dates") && !t.app.shows("Reviewer 1"));
    t.app.press("id:code-stop-reviews")?;
    t.app.wait_for_gone("id:code-stop-reviews", SOON)?;
    access.send_replace(None);
    t.app.wait_for("id:task-open")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("id:task-reviews-ask")?;
    assert_eq!(t.app.screen().count("id:review-open")?, 1);
    Ok(())
}

#[test]
fn a_version_goes_to_the_new_base_and_keeps_its_review() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            let (same, reviews) = (true, 1);
            moved(board, OnNewBase::Fits { same, reviews });
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("main has moved to dddddddddd")?;
    t.app.wait_for("text:/All checks have to run again./")?;
    t.app.wait_for("text:/reviews go on counting: 1./")?;
    assert!(!t.app.screen().matches("text:/has to be reviewed again/")?);
    t.app.wait_for("+as the run left it")?;
    t.app.press("id:task-rebase")?;

    t.app
        .wait_for("text:/Boki put version beef42 on the new base/")?;
    t.app.wait_for("Not run yet")?;
    t.app.wait_for("+as it is on main")?;
    let screen = t.app.screen();
    for gone in [
        "id:task-rebase",
        "id:task-new-base",
        "text:+as the run left it",
    ] {
        assert!(!screen.matches(gone)?, "{gone}");
    }
    assert!(screen.enabled("id:task-checks-run")?);
    // Whoever reads the answer is told what its reviewer has not seen.
    t.app.wait_for("text:/Kept on the new base/")?;
    assert_eq!(t.app.screen().count("id:review-open")?, 1);
    t.app.press("id:review-open")?;
    t.app
        .wait_for("text:/This answer is about version beef42.*has not seen the new base/")?;

    // The project changes its mind, and the same answer doesn't count any more.
    t.app.press("id:task-rules-change")?;
    t.app.press("id:rules-carry")?;
    t.app.press("id:rules-save")?;
    t.app.wait_for("text:/From before the new base/")?;
    t.app.wait_for("0 of 1 reviews")?;
    Ok(())
}

#[test]
fn a_conflict_names_its_files_and_leaves_the_way_back() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            let conflict = OnNewBase::Conflict {
                files: vec!["src/export.rs".into(), "src/dates.rs".into()],
                file_count: 5,
                program: false,
            };
            moved(board, conflict);
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app
        .wait_for("This change is in conflict with main, now at dddddddddd")?;
    t.app
        .wait_for("text:/Files in conflict: src/export.rs, src/dates.rs/")?;
    t.app.wait_for("text:/Nothing was changed./")?;
    let screen = t.app.screen();
    assert!(!screen.matches("id:task-rebase")?);
    assert!(screen.enabled("id:task-send-back")?);
    Ok(())
}

#[test]
fn a_review_is_asked_for_read_and_sent_back() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(BoardFixture::put_up)
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    // What leaves this computer, and whose allowance it takes, is said before the press.
    t.app.wait_for("The title, goal, conditions, delivery branch, the project’s checks with their commands and results, all changes and earlier findings go as text to the service of the model chosen for tasks: once for each reviewer, and again if a request fails. This uses that account’s allowance. Reviewers have no tools and can’t reach your files.")?;
    t.app.press("id:task-reviews-ask")?;
    t.app.wait_for("Reviewer 1")?;
    t.app.wait_for("Waiting for its turn")?;
    t.app.wait_for("id:task-reviews-stop")?;
    assert!(!t.app.screen().matches("id:task-reviews-ask")?);
    t.app.press("id:task-reviews-stop")?;
    t.app.wait_for("id:task-reviews-ask")?;
    assert_eq!(t.app.screen().count("id:review-open")?, 1);

    // One row for each reviewer. What came of the first try no longer counts.
    t.app.press("id:task-reviews-ask")?;
    t.app
        .wait_for("It loses the time zone. — Store the offset.")?;
    t.app.wait_for("No longer counts")?;
    assert_eq!(t.app.screen().count("id:review-open")?, 2);
    t.app.press("id:review-open >> nth=0")?;
    t.app.wait_for("Has to change")?;
    t.app.wait_for("src/export.rs:14")?;
    t.app.wait_for("Advice: Store the offset.")?;
    t.app.wait_for("all that was said")?;
    t.app.press("id:task-send-back")?;
    t.app.wait_for("- It loses the time zone.")?;
    t.app.press("id:send-back-confirm")?;
    t.app
        .wait_for("This task has changed since you opened it. Check it, then try again.")?;
    t.app.press("id:task-send-back")?;
    t.app.type_text("id:send-back-reason", "Test it too")?;
    t.app.press("id:send-back-confirm")?;
    t.app.wait_for("No version to check yet")?;
    Ok(())
}

#[test]
fn a_managed_task_approval_waits_in_code_inbox_and_stays_out_of_boki_chats() -> Result<(), String> {
    let mut t = open(vec![], |_| {});
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.wait_for("id:task-board")?;
    t.app.press("id:task-new")?;
    t.app.wait_for("id:task-draft")?;
    t.app.press("id:project-add")?;
    t.app.type_text("id:project-folder", "/tmp/widgets")?;
    t.app.press("id:project-verify")?;
    t.app.wait_for("github.com/smith/widgets · #12")?;
    t.app.press("id:project-confirm")?;
    t.app.wait_for("id:task-draft")?;
    t.app.type_text("id:task-title", "Test task")?;
    t.app.press("id:task-save")?;
    t.app.wait_for("id:task-open")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("id:task-start")?;
    t.app.press("id:task-start")?;
    t.app.wait_for("id:side-approval-bar")?;
    t.app.press("id:mode-boki")?;
    t.app.wait_for("id:home-page")?;
    assert!(!t.app.shows("Test task"));
    t.app.press_key("mod+k")?;
    t.app.wait_for("id:desktop-quick-dialog")?;
    assert!(!t.app.shows("Test task"));
    t.app.press_key("escape")?;
    t.app.wait_for_within("id:mode-code >> text:1", SOON)?;
    t.app.press("id:mode-code")?;
    t.app.press("id:code-inbox")?;
    t.app.wait_for("id:code-inbox-page")?;
    t.app.wait_for("id:code-task-inbox-row")?;
    assert!(t.app.screen().id("code-clear").is_err());
    t.app.press("id:code-task-inbox-row")?;
    t.app.wait_for("id:task-detail")?;
    t.app.wait_for("id:side-approval-bar")?;
    assert!(t.app.screen().enabled("id:side-approve-once")?);
    Ok(())
}

#[test]
fn a_task_that_failed_waits_in_the_inbox_and_opens_from_there() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            board.put_up();
            board.problem.set(Some(CodeWait::Failed));
        });
    });
    t.app.wait_for_within("id:mode-code >> text:1", SOON)?;
    t.enter_code()?;
    t.app
        .wait_for("id:code-task-problem >> text:Export dates")?;
    t.app
        .wait_for("id:code-task-problem >> text:/a check failed · widgets/")?;
    assert!(t.app.screen().id("code-clear").is_err());
    t.app.press("id:code-task-problem")?;
    t.app.wait_for("id:task-detail")?;
    Ok(())
}

/// As they wait for the user in `folder` since the service had no more.
fn limited(id: &str, title: &str, folder: &str, limit: Option<(&str, u64)>) -> Waiting {
    let brief = Brief {
        title: title.into(),
        ..Brief::default()
    };
    Waiting {
        task: Task {
            id: id.into(),
            ..new_task("test-project".into(), brief)
        },
        root: folder.into(),
        why: CodeWait::Failed,
        limit: limit.map(|(service, resets_at)| Limit {
            service: ReviewProfile {
                name: service.into(),
                hash: format!("sha256:{service}"),
            },
            scope: "account".into(),
            resets_at,
        }),
    }
}

#[test]
fn tasks_that_one_limit_stopped_share_a_row_and_an_approval_never_does() -> Result<(), String> {
    let sessions = ["alpha", "beta"]
        .map(|name| terminal_in(&format!("/work/{name}"), name, "working", "Session"));
    // In 2100, and in 2001.
    let (later, past) = (4_102_444_800_000, 1_000_000_000_000);
    let mut t = open(sessions.into(), |_| {
        *LIMITED.lock().unwrap() = vec![
            limited("task1", "Export dates", "/tmp/widgets", Some(("go", later))),
            limited("a", "First", "/work/alpha", Some(("go", later))),
            limited("b", "Second", "/work/alpha", Some(("go", later))),
            limited("c", "Third", "/work/beta", Some(("go", later))),
            limited("d", "Alone", "/work/beta", Some(("go", past))),
            limited("e", "Other", "/work/beta", Some(("other", later))),
            limited("f", "Unsaid", "/work/beta", None),
            limited("g", "Untold", "/work/beta", None),
        ];
        *BOARD.lock().unwrap() = Some(|board| {
            board.put_up();
            // It has begun again since, and asks.
            let start = tokio::sync::oneshot::channel().0;
            board.manage("task1".into(), 1, Action::Start, start);
        });
    });
    // The approval, the limit of three, and four of their own.
    t.app.wait_for_within("id:mode-code >> text:6", SOON)?;
    t.enter_code()?;
    t.app
        .wait_for("id:code-task-inbox-row >> text:Export dates")?;
    t.app
        .wait_for("id:code-task-limit >> text:go: limit used up")?;
    t.app
        .wait_for("id:code-task-limit >> text:/3 tasks stopped · Resets /")?;
    assert_eq!(t.app.screen().count("id:code-task-limit")?, 1);
    assert_eq!(t.app.screen().count("id:code-task-problem")?, 4);
    t.app
        .wait_for("id:code-task-problem >> text:/Limit used up · Reset .* · beta/")?;

    // What is seen in one project isn't counted for the others too.
    t.app.press("id:code-projects >> text:alpha")?;
    t.app
        .wait_for("id:code-task-limit >> text:/2 tasks stopped/")?;
    t.app.wait_for("5 waiting for you in other projects")?;
    t.app.press("id:code-projects >> text:beta")?;
    // One of them is left, so it says its name.
    t.app.wait_for("id:code-task-problem >> text:Third")?;
    assert_eq!(t.app.screen().count("id:code-task-limit")?, 0);
    t.app.press("id:code-projects >> text:All")?;

    t.app.press("id:code-task-limit")?;
    t.app.wait_for("id:code-task-problem >> text:Second")?;
    assert_eq!(t.app.screen().count("id:code-task-problem")?, 7);
    t.app.press("id:code-task-problem >> text:Second")?;
    t.app.wait_for("id:task-detail")?;

    // The first of them goes on, so the limit has the time of the next one. It stays open.
    let mut left = LIMITED.lock().unwrap().clone();
    left.retain(|it| it.task.id != "a");
    for it in &mut left[1..3] {
        it.limit.as_mut().unwrap().resets_at += 4_000;
    }
    *LIMITED.lock().unwrap() = left;
    t.app.press("id:code-inbox")?;
    t.app
        .wait_for("id:code-task-limit >> text:/2 tasks stopped/")?;
    t.app.wait_for("id:code-task-problem >> text:Second")?;
    t.app.press("id:code-task-limit")?;
    t.app
        .wait_for_gone("id:code-task-problem >> text:Second", SOON)?;
    Ok(())
}

/// The board lists 30 tasks at first, and the one that waits can be an older one.
#[test]
fn a_waiting_task_beyond_the_first_page_opens_with_its_approval() -> Result<(), String> {
    let mut t = open(
        vec![terminal(
            "t1",
            Some("claude-code"),
            "blocked",
            "Local question",
        )],
        |_| {
            *BOARD.lock().unwrap() = Some(|board| {
                board.put_up();
                let newer = (0..30).map(|n| Task {
                    id: format!("newer{n}"),
                    ..new_task("test-project".into(), Brief::default())
                });
                board.tasks.borrow_mut().splice(0..0, newer);
                board.manage(
                    "task1".into(),
                    1,
                    Action::Start,
                    tokio::sync::oneshot::channel().0,
                );
                board.store.update(|state| {
                    let mut old = state.pending_approvals["code-123"].clone();
                    old.attempt_id = "old-attempt".into();
                    old.target = "Wrong attempt".into();
                    state.pending_approvals.insert("code-old".into(), old);
                });
            });
        },
    );
    t.enter_code()?;
    t.app
        .wait_for("id:code-task-inbox-row >> text:Export dates")?;
    t.app.wait_for("id:code-task-inbox-row >> text:/widgets/")?;
    assert_eq!(t.app.screen().count("id:code-task-inbox-row")?, 1);
    t.app
        .wait_for("id:code-task-inbox-row >> text:/Write tests/")?;
    assert_eq!(
        t.app
            .screen()
            .count("id:code-task-inbox-row >> text:/Wrong attempt/")?,
        0
    );
    let access = ACCESS.lock().unwrap().take().unwrap();
    access.send_replace(Some(DependencyError::GhOffline));
    t.app.wait_for_gone("id:code-task-inbox-row", SOON)?;
    t.app.wait_for("id:code-inbox-row >> text:Local question")?;
    access.send_replace(None);
    t.app
        .wait_for("id:code-task-inbox-row >> text:Export dates")?;
    t.app.press("id:code-task-inbox-row")?;
    t.app.wait_for("id:task-detail >> text:Export dates")?;
    t.app.wait_for("id:side-approval-bar")?;
    assert!(t.app.screen().enabled("id:side-approve-once")?);
    Ok(())
}

#[test]
fn the_user_lets_a_project_go_on_by_itself_and_holds_it_back() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| board.put_up());
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.wait_for("id:task-open")?;
    assert!(!t.app.screen().matches("id:automatic-pause")?);
    t.app.press("id:board-project")?;
    t.app.press("text:/smith.widgets/")?;
    t.app.press("id:project-rules")?;
    t.app.wait_for("id:project-automatic-switch")?;
    t.app
        .wait_for("text:/Boki runs the commands above by itself/")?;

    // It is not a part of what is saved, and leaves what the user typed alone.
    t.app.type_text("id:rules-name", " on Linux")?;
    let is_on = |t: &Test| {
        let state = t
            .app
            .screen()
            .accessibility_state("id:project-automatic-switch");
        state.map(|state| state.checked)
    };
    assert_eq!(is_on(&t)?, Some(nsh_core::Checked::False));
    t.app.press("id:project-automatic-switch")?;
    t.app.settle();
    assert_eq!(is_on(&t)?, Some(nsh_core::Checked::True));
    let typed = t.app.screen().input_field_text("id:rules-name")?;
    assert_eq!(typed, Some("Tests on Linux"));

    // What the bot that reports to them hears is a decision of its own.
    let hears = |t: &Test| {
        let state = t
            .app
            .screen()
            .accessibility_state("id:project-chief-switch");
        state.map(|state| state.checked)
    };
    assert_eq!(hears(&t)?, Some(nsh_core::Checked::False));
    t.app.press("id:project-chief-switch")?;
    t.app.settle();
    assert_eq!(hears(&t)?, Some(nsh_core::Checked::True));
    t.app.press("id:board-back")?;
    t.app.wait_for("main · Checks run automatically")?;
    t.app
        .wait_for("Checks run automatically in smith/widgets")?;

    // One button for both, so that the keyboard stays on it.
    let button = t.app.screen().id("automatic-pause")?;
    t.app.press("id:automatic-pause")?;
    t.app.wait_for("Automatic progress is paused")?;
    t.app.wait_for("Resume all")?;
    assert_eq!(t.app.screen().id("automatic-pause")?, button);
    t.app.press("id:automatic-pause")?;
    t.app.wait_for("Pause all")?;
    Ok(())
}

#[test]
fn the_user_allows_a_number_of_starts_and_queues_a_task() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            board.put_up();
            board.record.borrow_mut().clear();
            board.before.replace(vec![Before {
                title: "First".into(),
                is_gone: false,
            }]);
            board.store.update(|state| {
                state.providers.push(boki_app::store::ProviderRecord {
                    profile_hash: "fixture-Main".into(),
                    id: "Main".into(),
                    name: "Main".into(),
                    model: "alias".into(),
                    protocol: "openai-chat".into(),
                    base_url: "http://localhost".into(),
                    enabled: true,
                    key_state: boki_app::store::ProviderKeyState::Stored,
                    answer_limit: None,
                });
            });
        });
    });
    let access = ACCESS.lock().unwrap().take().unwrap();
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.wait_for("id:task-open")?;
    t.app.press("id:board-project")?;
    t.app.press("text:/smith.widgets/")?;
    t.app.press("id:project-rules")?;
    t.app.wait_for("id:project-starts-allow")?;
    // Nothing is chosen for the user.
    assert!(!t.app.screen().enabled("id:project-starts-allow")?);
    t.app.press("id:project-starts-service")?;
    t.app.press("text:/Main/")?;
    t.app.press("id:project-starts-count")?;
    t.app.press("Up to 3")?;
    t.app.press("id:project-starts-fixes")?;
    t.app.press("id:project-starts-allow")?;
    t.app
        .wait_for("Boki may start 3 more, repairs included, with Main")?;
    t.app.press("id:board-back")?;
    t.app.wait_for("Starts that Boki has left: 3")?;

    // It can be queued while it still waits, but not started.
    t.app.press("id:task-open")?;
    t.app
        .wait_for("Unfinished tasks that come first: 1. You can change them below.")?;
    t.app.wait_for("Add to queue")?;
    assert!(!t.app.screen().matches("id:task-start")?);
    t.app.press("id:task-queue")?;
    t.app.wait_for("Take out of queue")?;
    t.app.press("id:board-back")?;
    t.app.wait_for("text:/In the queue/")?;

    // It can be held back while GitHub is away, when the board can't be shown.
    access.send_replace(Some(DependencyError::GhOffline));
    t.app.wait_for("id:code-pause-all")?;
    t.app.press("id:code-pause-all")?;
    t.app.wait_for_gone("id:code-pause-all", SOON)?;
    access.send_replace(None);
    t.app.wait_for("Automatic progress is paused")?;
    Ok(())
}

#[test]
fn the_board_opens_the_original_screenshot_with_its_commit() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            to_accept(board, Merges::Ready);
            board
                .record
                .borrow_mut()
                .push(evidence(Fact::Screenshot, By::User, ""));
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-screenshot")?;
    t.app.wait_for(&format!("2 × 1 · {}", "c".repeat(40)))?;
    t.app.press("id:task-screenshot-close")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("id:task-add-screenshot")?;
    Ok(())
}

#[test]
fn nobody_agrees_to_rules_that_are_not_on_the_page_yet() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            board.put_up();
            board.is_reading.set(true);
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.wait_for("id:task-open")?;
    t.app.press("id:board-project")?;
    t.app.press("text:/smith.widgets/")?;
    t.app.press("id:project-rules")?;
    t.app.wait_for("id:project-automatic-switch")?;
    assert!(!t.app.screen().matches("id:project-rules")?);
    let state = t
        .app
        .screen()
        .accessibility_state("id:project-automatic-switch")?;
    assert!(state.disabled);
    Ok(())
}

#[test]
fn a_task_says_what_boki_does_by_itself_and_why_it_stopped() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            board.put_up();
            let check = &board.rules.borrow().as_ref().unwrap().checks[0].clone();
            let step = AutoStep::Check {
                check: check.name.clone(),
                definition: check.definition(),
            };
            let intent = |record: u64, ground| Intent {
                task: "task1".into(),
                project: "test-project".into(),
                candidate: Some("v1".into()),
                record,
                step: step.clone(),
                ground,
                at: 5,
                // The one entry of the record that is a result has this id.
                request: format!("e{record}"),
            };
            board.does.replace(Some(Automation {
                on: true,
                has_room: true,
                queued: Switch::default(),
                starts: Allowance::default(),
                before: vec![],
                failed: None,
                next: Next::NeedsYou(Some(AutoStep::AskReviews), Need::CostsModel),
                begun: vec![intent(0, Ground::NotRun), intent(1, Ground::Unfinished)],
            }));
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("Waiting for you")?;
    let why =
        "The checks have passed. Asking reviewers uses your model quota, so Boki leaves it to you.";
    t.app.wait_for(why)?;
    t.app.press("id:automatic-steps")?;
    t.app
        .wait_for("text:/Passed · Attempt 2 of 3 · Started because the run before didn’t finish .* Version beef42/")?;
    t.app
        .wait_for("text:/No result · Attempt 1 of 3 · Started because there was no result yet/")?;
    Ok(())
}

#[test]
fn checks_that_wait_for_their_turn_can_be_called_off() -> Result<(), String> {
    let mut t = open(vec![], |_| {
        *BOARD.lock().unwrap() = Some(|board| {
            board.put_up();
            board.waits.set(true);
        });
    });
    t.enter_code()?;
    t.app.press("id:code-board")?;
    t.app.press("id:task-open")?;
    t.app.wait_for("Your checks are next")?;
    assert!(t.app.screen().enabled("id:task-checks-stop")?);
    assert!(!t.app.screen().matches("id:task-checks-run")?);
    Ok(())
}
