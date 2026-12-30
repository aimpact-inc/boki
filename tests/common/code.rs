//! An isolated hc subscription plus a read-only GitHub CLI test double.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;

/// What the core does with a launch, and the one terminal it knows.
#[derive(Default)]
enum Core {
    #[default]
    Refuses,
    /// It takes the request and answers nothing.
    Silent,
    Runs(Option<(Child, Value)>),
}

pub struct CodeFixture {
    root: TempDir,
    done: Arc<AtomicBool>,
    refused: Arc<AtomicUsize>,
    core: Arc<Mutex<Core>>,
}

impl CodeFixture {
    pub fn new() -> Self {
        Self::on_core("fixture")
    }

    pub fn on_core(core: &'static str) -> Self {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let refused = Arc::new(AtomicUsize::new(0));
        let state = Arc::new(Mutex::new(Core::default()));
        let fixture = Self {
            root,
            done,
            refused: refused.clone(),
            core: state.clone(),
        };
        let socket = UnixListener::bind(fixture.socket()).unwrap();
        let done = fixture.done.clone();
        std::thread::spawn(move || {
            for mut stream in socket.incoming().flatten() {
                if done.load(Ordering::SeqCst) {
                    break;
                }
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                for (method, result) in [
                    (
                        "hello",
                        json!({
                            "generation":1, "framed":false, "core":{"id":core},
                            "features":["framed","attach","events","status","automatic_input"]
                        }),
                    ),
                    ("events.subscribe", json!({"terminals":[]})),
                ] {
                    line.clear();
                    if input.read_line(&mut line).unwrap_or_default() == 0 {
                        break;
                    }
                    let message: Value = serde_json::from_str(&line).unwrap();
                    if method == "events.subscribe" {
                        let mut state = state.lock().unwrap();
                        if let Core::Runs(Some((child, facts))) = &mut *state
                            && facts["state"] == "live"
                            && let Some(status) = child.try_wait().unwrap()
                        {
                            facts["state"] = json!("finished");
                            facts["exit_code"] = json!(status.code());
                        }
                        let known = match (&mut *state, message["method"].as_str()) {
                            (Core::Runs(known), Some("terminal.run")) => {
                                let asked = &message["params"];
                                let argv: Vec<_> =
                                    asked["argv"].as_array().unwrap().iter().collect();
                                let argv: Vec<_> =
                                    argv.iter().map(|a| a.as_str().unwrap()).collect();
                                let child = Command::new(argv[0])
                                    .args(&argv[1..])
                                    .current_dir(asked["cwd"].as_str().unwrap())
                                    .stdin(Stdio::null())
                                    .stdout(Stdio::null())
                                    .stderr(Stdio::null())
                                    .spawn()
                                    .unwrap();
                                let facts = json!({
                                    "address":"t0", "created_ms":1, "pid":child.id(),
                                    "name":asked["name"], "labels":asked["labels"],
                                    "cwd":asked["cwd"], "state":"live", "exit_code":null,
                                });
                                *known = Some((child, facts.clone()));
                                Some(facts)
                            }
                            (Core::Runs(Some((_, known))), Some("terminal.list")) => {
                                Some(json!({"terminals":[known]}))
                            }
                            (Core::Runs(Some((_, known))), Some("terminal.get")) => {
                                Some(known.clone())
                            }
                            (Core::Silent, Some("terminal.run")) => break,
                            _ => None,
                        };
                        if let Some(known) = known {
                            let reply = json!({"jsonrpc":"2.0","id":1, "result":known});
                            let _ = writeln!(stream, "{reply}");
                            break;
                        }
                        match message["method"].as_str() {
                            Some("terminal.list") => {}
                            Some("terminal.get" | "terminal.kill") => {
                                let error = json!({"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"no such terminal"}});
                                let _ = writeln!(stream, "{error}");
                                break;
                            }
                            Some("terminal.run") => {
                                refused.fetch_add(1, Ordering::SeqCst);
                                let error = json!({"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"launch refused"}});
                                let _ = writeln!(stream, "{error}");
                                break;
                            }
                            _ => assert_eq!(message["method"], method),
                        }
                    } else {
                        assert_eq!(message["method"], method);
                    }
                    let reply = json!({"jsonrpc":"2.0","id":1, "result":result});
                    let _ = writeln!(stream, "{reply}");
                }
            }
        });
        // A freshly generated executable can spend longer in macOS startup than the
        // API deadline. Share the program, while keeping its responses private per test.
        std::os::unix::fs::symlink(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/code-github.sh"),
            fixture.gh(),
        )
        .unwrap();
        fixture.set_sha(&"a".repeat(40));
        fixture.state("ok");
        let probe = Command::new(fixture.gh())
            .args(["api", "--hostname", "github.com", "--include", "user"])
            .output()
            .unwrap();
        assert!(
            probe.status.success() && probe.stdout.ends_with(br#"{"id":17,"login":"fixture"}"#),
            "fixture did not start: {probe:?}"
        );
        fixture
    }

    pub fn refusals(&self) -> usize {
        self.refused.load(Ordering::SeqCst)
    }

    pub fn answer_no_launch(&self) {
        *self.core.lock().unwrap() = Core::Silent;
    }

    /// Also forgets the terminal of an earlier launch, as a core does a day after it finished.
    pub fn run_launches(&self) {
        *self.core.lock().unwrap() = Core::Runs(None);
    }

    /// As when the computer shuts down.
    pub fn end_terminal(&self) {
        if let Core::Runs(Some((child, facts))) = &mut *self.core.lock().unwrap() {
            let _ = child.kill();
            let _ = child.wait();
            facts["state"] = json!("finished");
        }
    }

    pub fn socket(&self) -> PathBuf {
        self.root.path().join("core.sock")
    }

    pub fn gh(&self) -> PathBuf {
        self.root.path().join("gh")
    }

    pub fn state(&self, status: &str) {
        fs::write(self.root.path().join("state"), status).unwrap();
    }

    pub fn set_sha(&self, sha: &str) {
        fs::write(self.root.path().join("sha"), sha).unwrap();
    }

    pub fn connect(&self, dir: &Path, repo: &str) {
        let output = Command::new("git")
            .current_dir(dir)
            .args([
                "config",
                "--local",
                "remote.origin.url",
                &format!("https://github.com/{repo}.git"),
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
    }
}

impl Drop for CodeFixture {
    fn drop(&mut self) {
        self.end_terminal();
        self.done.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(self.socket());
    }
}
