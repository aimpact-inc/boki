//! An isolated `hc` that really runs programs, without a terminal, plus a read-only GitHub CLI test
//! double.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;

/// Nothing of whoever runs the test, above all not their Git settings.
pub fn environment(home: &Path) -> BTreeMap<OsString, OsString> {
    let home = home.as_os_str();
    [
        ("HOME", home),
        ("XDG_CONFIG_HOME", home),
        ("GIT_CONFIG_GLOBAL", "/dev/null".as_ref()),
        ("GIT_CONFIG_SYSTEM", "/dev/null".as_ref()),
        ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin".as_ref()),
    ]
    .map(|(name, value)| (name.into(), value.to_owned()))
    .into()
}

pub struct CodeFixture {
    root: TempDir,
    done: Arc<AtomicBool>,
    launches: Arc<AtomicUsize>,
    launch: Arc<Mutex<Launched>>,
    terminals: Arc<Mutex<Vec<Terminal>>>,
}

/// What becomes of `terminal.run`.
#[derive(Clone, Copy, PartialEq)]
pub enum Launched {
    Answered,
    Refused,
    /// Nothing runs, and there is no answer.
    Silent,
    /// It runs, and there is no answer.
    Lost,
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

/// None: there is no such terminal.
fn answer(
    terminals: &mut Vec<Terminal>,
    launch: usize,
    method: &str,
    params: &Value,
) -> Option<Value> {
    let mut named = terminals
        .iter_mut()
        .filter(|it| it.facts["address"] == params["terminal"]);
    Some(match method {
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
                "address": format!("t{launch}"), "created_ms": launch,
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
        "terminal.get" => named.next()?.now(),
        "terminal.kill" => {
            let terminal = named.next()?;
            let _ = terminal.child.kill();
            let _ = terminal.child.wait();
            terminal.now()
        }
        other => panic!("{other}"),
    })
}

fn serve(
    mut stream: UnixStream,
    core: &str,
    terminals: &Mutex<Vec<Terminal>>,
    launches: &AtomicUsize,
    launch: &Mutex<Launched>,
) {
    let mut input = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    for step in 0..2 {
        line.clear();
        if input.read_line(&mut line).unwrap_or_default() == 0 {
            break;
        }
        let message: Value = serde_json::from_str(&line).unwrap();
        let method = message["method"].as_str().unwrap();
        let launch = *launch.lock().unwrap();
        let run = method == "terminal.run";
        if run {
            launches.fetch_add(1, Ordering::SeqCst);
        }
        let result = if step == 0 {
            assert_eq!(method, "hello");
            Some(json!({
                "generation":1, "framed":false, "core":{"id":core},
                "features":["framed","attach","events","status","automatic_input"]
            }))
        } else if run && launch == Launched::Silent {
            break;
        } else if run && launch == Launched::Refused {
            None
        } else {
            let mut terminals = terminals.lock().unwrap();
            let count = launches.load(Ordering::SeqCst);
            answer(&mut terminals, count, method, &message["params"])
        };
        if run && launch == Launched::Lost {
            break;
        }
        let Some(result) = result else {
            let error = json!({"code":-32000,"message":"refused"});
            let error = json!({"jsonrpc":"2.0","id":1,"error":error});
            let _ = writeln!(stream, "{error}");
            break;
        };
        let reply = json!({"jsonrpc":"2.0","id":1, "result":result});
        let _ = writeln!(stream, "{reply}");
    }
}

impl CodeFixture {
    pub fn new() -> Self {
        Self::on_core("fixture")
    }

    pub fn on_core(core: &'static str) -> Self {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let launches = Arc::new(AtomicUsize::new(0));
        let fixture = Self {
            root,
            done,
            launches: launches.clone(),
            launch: Arc::new(Mutex::new(Launched::Answered)),
            terminals: Arc::default(),
        };
        let terminals = fixture.terminals.clone();
        let launch = fixture.launch.clone();
        let socket = UnixListener::bind(fixture.socket()).unwrap();
        let done = fixture.done.clone();
        std::thread::spawn(move || {
            // Each on its own, as with `hc`: one that waits must not keep the others from an answer.
            for stream in socket.incoming().flatten() {
                if done.load(Ordering::SeqCst) {
                    break;
                }
                let (terminals, launches) = (terminals.clone(), launches.clone());
                let launch = launch.clone();
                std::thread::spawn(move || serve(stream, core, &terminals, &launches, &launch));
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

    pub fn launch(&self, launched: Launched) {
        *self.launch.lock().unwrap() = launched;
    }

    pub fn launches(&self) -> usize {
        self.launches.load(Ordering::SeqCst)
    }

    /// As when the computer shuts down.
    pub fn end_terminals(&self) {
        for terminal in self.terminals.lock().unwrap().iter_mut() {
            let _ = terminal.child.kill();
            let _ = terminal.child.wait();
        }
    }

    /// As a core does a day after they have finished.
    pub fn forget_terminals(&self) {
        self.end_terminals();
        self.terminals.lock().unwrap().clear();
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

    /// Where GitHub keeps the branches that Boki pushes.
    pub fn hub(&self) -> PathBuf {
        self.root.path().join("hub.git")
    }

    /// What GitHub says about the pull request, see the script. None: as by itself.
    pub fn pull(&self, what: &str, says: Option<&str>) {
        let file = self.root.path().join(format!("pull-{what}"));
        match says {
            Some(says) => fs::write(file, says).unwrap(),
            None => fs::remove_file(file).unwrap(),
        }
    }

    /// A file that the script has written.
    pub fn got(&self, file: &str) -> String {
        fs::read_to_string(self.root.path().join(file)).unwrap_or_default()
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
        self.end_terminals();
        self.done.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(self.socket());
    }
}
