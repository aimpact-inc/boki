//! Code mode against a made-up `hc`. Its messages have the shapes that `hc` 0.1.23 sends.
#![cfg(target_os = "macos")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use boki_app::code::CodeStore;
use boki_app::desktop::desktop_shell;
use boki_app::store::{BokiState, BokiStore, DesktopTab};
use boki_app::ui::ensure_boki_theme;
use nsh_core::geometry::{Points, Size};
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_engine::{EngineConfig, Environment, Root};
use nsh_testing::Headless;
use serde_json::{Value, json};

const DATA: u8 = 0;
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
    json!({"seq": 2, "terminal": address, "type": "status", "data": {
        "records": {}, "reported": true, "status_ms": 9,
        "status": {"app": "claude-code", "state": state},
    }})
}

#[derive(Default)]
struct Core {
    terminals: Vec<Value>,
    features: Vec<&'static str>,
    listeners: Vec<UnixStream>,
    /// What a terminal shows, in the pieces the socket gives it.
    shows: Vec<Vec<u8>>,
    /// The kind and the payload of every frame that came for a terminal.
    heard: Vec<(u8, Vec<u8>)>,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<Core>>);

impl Fake {
    fn lock(&self) -> MutexGuard<'_, Core> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(socket: &PathBuf, terminals: Vec<Value>) -> Self {
        let fake = Self(Arc::new(Mutex::new(Core {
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
        let mut from = BufReader::new(stream.try_clone().ok()?);
        let mut line = String::new();
        from.read_line(&mut line).ok()?;
        let hello: Value = serde_json::from_str(&line).ok()?;
        let framed = hello["params"]["framed"] == true;
        let result = json!({
            "generation": 1, "version": "0.1.23", "framed": framed, "methods": [],
            "core": {"id": "a", "name": "a"}, "features": self.lock().features,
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
        read_frame(&mut from)?;
        let result = json!({
            "channel": 4, "automatic_input": true, "resize_notifications": false,
            "terminal": self.lock().terminals[0],
        });
        let reply = json!({"jsonrpc": "2.0", "id": 1, "result": result}).to_string();
        stream.write_all(&frame(0, DATA, reply.as_bytes())).ok()?;
        for piece in self.lock().shows.clone() {
            stream.write_all(&piece).ok()?;
            thread::sleep(Duration::from_millis(15));
        }
        while let Some(heard) = read_frame(&mut from) {
            self.lock().heard.push(heard);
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

fn read_frame(from: &mut impl std::io::Read) -> Option<(u8, Vec<u8>)> {
    let mut head = [0; 9];
    from.read_exact(&mut head).ok()?;
    let length = u32::from_le_bytes(head[5..].try_into().unwrap());
    let mut payload = vec![0; length as usize];
    from.read_exact(&mut payload).ok()?;
    Some((head[4], payload))
}

/// The window finds its socket here, so one test runs at a time.
static SOCKET: Mutex<Option<PathBuf>> = Mutex::new(None);
static TURN: Mutex<()> = Mutex::new(());

#[component]
fn Window() -> impl IntoElement {
    ensure_boki_theme();
    provide_context(BokiStore::new_with_state(BokiState {
        tray_ready: true,
        desktop_tab: DesktopTab::Team,
        ..BokiState::default()
    }));
    if let Some(socket) = SOCKET.lock().unwrap().clone() {
        provide_context(CodeStore::follow(socket));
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
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    // The path of a socket has to be short.
    let dir = tempfile::tempdir_in("/tmp").expect("a directory");
    let socket = dir.path().join("hc.sock");
    let core = Fake::start(&socket, terminals);
    prepare(&mut core.lock());
    *SOCKET.lock().unwrap() = Some(socket);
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
    t.app.press("id:mode-code")?;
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
    t.app.press("id:mode-code")?;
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

/// Where on the screen `words` stand among the texts.
fn order(app: &Headless, words: &str) -> usize {
    let texts = app.screen().texts();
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
    t.app.press("id:mode-code")?;
    // It is away from its project, so it names it.
    t.app.wait_for("Codex · Needs you · beta")?;
    assert!(order(&t.app, "Asks") < order(&t.app, "Rests"));
    assert!(t.app.screen().texts().iter().all(|text| *text != "beta"));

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
    t.app.press("id:mode-code")?;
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
    t.app.press("id:mode-code")?;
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
    t.app.press("id:mode-code")?;
    t.app.wait_for("Your coding terminals need an update")?;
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
    t.app.press("id:mode-code")?;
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
    t.app.press("id:mode-code")?;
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
    let mut app = start();
    app.wait_for("id:home-page")?;
    assert!(app.screen().id("mode-code").is_err());
    Ok(())
}
