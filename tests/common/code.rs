//! An isolated `hc` that really runs programs, without a terminal, plus a read-only GitHub CLI test
//! double.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use tempfile::TempDir;

pub struct CodeFixture {
    root: TempDir,
    done: Arc<AtomicBool>,
}

struct Terminal {
    child: Child,
    facts: Value,
}

impl Terminal {
    /// As `hc` tells it now.
    fn now(&mut self) -> Value {
        if let Some(status) = self.child.try_wait().unwrap() {
            self.facts["state"] = json!("finished");
            self.facts["exit_code"] = json!(status.code());
        }
        self.facts.clone()
    }
}

fn answer(terminals: &mut Vec<Terminal>, method: &str, params: &Value) -> Value {
    let place = params["terminal"].as_str().unwrap_or_default();
    let place = place.trim_start_matches('t').parse::<usize>();
    match method {
        "events.subscribe" => json!({"terminals":[]}),
        "terminal.run" => {
            let argv: Vec<_> = params["argv"].as_array().unwrap().iter().collect();
            let word = |at: usize| argv[at].as_str().unwrap();
            let child = Command::new(word(0))
                .args((1..argv.len()).map(word))
                .current_dir(params["cwd"].as_str().unwrap())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let facts = json!({
                "address": format!("t{}", terminals.len()), "created_ms": terminals.len() + 1,
                "pid": child.id(), "name": params["name"], "labels": params["labels"],
                "cwd": params["cwd"], "state": "live", "exit_code": null,
            });
            terminals.push(Terminal { child, facts });
            terminals.last_mut().unwrap().now()
        }
        "terminal.list" => {
            let labels = params["labels"].as_object().unwrap();
            let all = terminals.iter_mut().map(Terminal::now);
            let same = |it: &Value| {
                labels
                    .iter()
                    .all(|(name, value)| it["labels"][name] == *value)
            };
            json!({"terminals": all.filter(same).collect::<Vec<_>>()})
        }
        "terminal.get" => terminals[place.unwrap()].now(),
        "terminal.kill" => {
            let terminal = &mut terminals[place.unwrap()];
            let _ = terminal.child.kill();
            let _ = terminal.child.wait();
            terminal.now()
        }
        other => panic!("{other}"),
    }
}

impl CodeFixture {
    pub fn new() -> Self {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let fixture = Self { root, done };
        let socket = UnixListener::bind(fixture.socket()).unwrap();
        let done = fixture.done.clone();
        std::thread::spawn(move || {
            let mut terminals = vec![];
            for mut stream in socket.incoming().flatten() {
                if done.load(Ordering::SeqCst) {
                    break;
                }
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                for step in 0..2 {
                    line.clear();
                    if input.read_line(&mut line).unwrap_or_default() == 0 {
                        break;
                    }
                    let message: Value = serde_json::from_str(&line).unwrap();
                    let method = message["method"].as_str().unwrap();
                    let result = if step == 0 {
                        assert_eq!(method, "hello");
                        json!({
                            "generation":1, "framed":false, "core":{"id":"fixture"},
                            "features":["framed","attach","events","status","automatic_input"]
                        })
                    } else {
                        answer(&mut terminals, method, &message["params"])
                    };
                    let reply = json!({"jsonrpc":"2.0","id":1, "result":result});
                    let _ = writeln!(stream, "{reply}");
                }
            }
            for mut terminal in terminals {
                let _ = terminal.child.kill();
                let _ = terminal.child.wait();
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

    pub fn socket(&self) -> PathBuf {
        self.root.path().join("core.sock")
    }

    pub fn gh(&self) -> PathBuf {
        self.root.path().join("gh")
    }

    pub fn state(&self, status: &str) {
        fs::write(self.root.path().join("state"), status).unwrap();
    }

    /// Whether anybody has asked while the state was `offline`.
    pub fn was_missed(&self) -> bool {
        self.root.path().join("refused").exists()
    }

    /// How often somebody was turned away while the state was `offline` or `revoked`.
    pub fn misses(&self) -> usize {
        let refused = fs::read_to_string(self.root.path().join("refused"));
        refused.unwrap_or_default().lines().count()
    }

    /// Runs in every call of `gh`, before the answer.
    pub fn hook(&self, script: &str) {
        fs::write(self.root.path().join("hook"), script).unwrap();
    }

    /// Whether GitHub still has a branch. It has every one that nobody took away.
    pub fn has_branch(&self, name: &str, has: bool) {
        let gone = self.root.path().join(format!("gone-{name}"));
        if has {
            fs::remove_file(gone).unwrap();
        } else {
            fs::write(gone, "").unwrap();
        }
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
        self.done.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(self.socket());
    }
}
