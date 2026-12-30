//! An isolated hc subscription plus a read-only GitHub CLI test double.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::{Value, json};
use tempfile::TempDir;

pub struct CodeFixture {
    root: TempDir,
    done: Arc<AtomicBool>,
    refused: Arc<AtomicUsize>,
}

impl CodeFixture {
    pub fn new() -> Self {
        Self::on_core("fixture")
    }

    pub fn on_core(core: &'static str) -> Self {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let refused = Arc::new(AtomicUsize::new(0));
        let fixture = Self {
            root,
            done,
            refused: refused.clone(),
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
                        match message["method"].as_str() {
                            Some("terminal.list") => {}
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
        self.done.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(self.socket());
    }
}
