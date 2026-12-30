//! A project with a repository, and a Host with the real Device and Worker on it. `hc`, GitHub and
//! the model are stand-ins.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use boki_app::bridge::{PersonalHostBridge, PersonalHostConfig, RuntimeSource};
use boki_app::managed::{Action, Handover, Leftover, Merge, Phase, Report, Work, WorkAction};
use boki_app::tasks::{
    Brief, Candidate, Check, Evidence, EvidenceStore, Fact, Opinion, Outcome, Reviews, Rules,
    TaskAction, TaskChange, TaskCommand, TaskDone, TaskError, Worth,
};
use byok_kernel::TenantId;
use byok_store::SqliteStore;
use byok_store::runs::{Place, RowChange, RunStore as _, write_rows};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::code::CodeFixture;
use super::host::{find_boki_worker_binary, find_pi_runtime_binary, open_real_host};
use super::model::{Model, text};

pub const KEY: &str = "sk-task-work";
pub const SECRET: &str = "BOKI_TEST_OWN_SECRET";

pub struct Shop {
    pub code: CodeFixture,
    pub model: Model,
    pub url: String,
    _tmp: TempDir,
    pub root: PathBuf,
    pub repo: PathBuf,
}

/// `before` and `after` are pieces of shell that a test writes. In them `$PPID` is Boki.
pub const SHIM: &str = r#"#!/bin/sh
here=${0%/bin/git}
printf '%s\n' "$*" >> "$here/log"
[ -f "$here/before" ] && . "$here/before"
/usr/bin/git "$@"
code=$?
[ -f "$here/after" ] && . "$here/after"
exit $code
"#;

pub fn tenant() -> TenantId {
    TenantId::new("tenant-boki").unwrap()
}

/// What a check and Git see: nothing of whoever runs the test.
pub fn environment(root: &Path) -> BTreeMap<OsString, OsString> {
    let home = root.to_str().unwrap();
    // Relative to where the Host runs, which is neither the repository nor a copy.
    let up = std::env::current_dir().unwrap().components().count() - 1;
    let strange = format!("{}{home}/strange", "../".repeat(up).trim_end_matches('/'));
    [
        ("HOME", home),
        ("XDG_CONFIG_HOME", home),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
        // A test can put a program into the second one.
        (
            "PATH",
            &format!(".:{strange}:{home}/bin:/usr/bin:/bin:/usr/sbin:/sbin"),
        ),
        (SECRET, "own"),
    ]
    .map(|(name, value)| (name.into(), value.into()))
    .into()
}

pub fn git(folder: &Path, arguments: &[&str]) -> String {
    let ran = Command::new("/usr/bin/git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(arguments)
        .current_dir(folder)
        .env("HOME", folder)
        .env("XDG_CONFIG_HOME", folder)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(ran.status.success(), "git {arguments:?}: {ran:?}");
    String::from_utf8(ran.stdout).unwrap().trim_end().to_owned()
}

pub fn write(path: &Path, content: &str) {
    std::fs::write(path, content).unwrap();
}

pub fn commit(folder: &Path, message: &str) -> String {
    git(folder, &["add", "."]);
    git(folder, &["commit", "-q", "-m", message]);
    git(folder, &["rev-parse", "HEAD"])
}

pub fn call(name: &str, arguments: Value) -> Value {
    json!([name, arguments])
}

pub fn makes(path: &str, content: &str) -> Value {
    call("write", json!({"path": path, "content": content}))
}

pub fn runs(command: &str) -> Value {
    call("bash", json!({"command": command}))
}

pub fn doing(calls: &[Value]) -> String {
    format!("[[calls]] {}", json!(calls))
}

pub async fn until<T>(what: &str, mut look: impl AsyncFnMut() -> Option<T>) -> T {
    let looking = async {
        loop {
            if let Some(found) = look().await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let found = tokio::time::timeout(Duration::from_secs(60), looking).await;
    found.unwrap_or_else(|_| panic!("never: {what}"))
}

pub fn alive(pid: &str) -> bool {
    let state = Command::new("/bin/ps")
        .args(["-o", "state=", "-p", pid.trim()])
        .output();
    let state = String::from_utf8(state.unwrap().stdout).unwrap();
    !state.trim().is_empty() && !state.starts_with('Z')
}

impl Shop {
    pub async fn new() -> Self {
        Self::reporting(Some("test")).await
    }

    pub async fn reporting(served: Option<&'static str>) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("shop");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        write(&repo.join("price.txt"), "1\n");
        write(&repo.join(".gitignore"), "ignored/\n");
        let base = commit(&repo, "base");
        let code = CodeFixture::new();
        code.connect(&repo, "sample/shop");
        code.set_sha(&base);
        let model = Model::default();
        let url = model.serve_reporting(served).await;
        Self {
            code,
            model,
            url,
            _tmp: tmp,
            root,
            repo,
        }
    }

    pub async fn open(&self) -> Arc<PersonalHostBridge> {
        open(&self.root, &self.code.socket(), &self.code.gh(), &self.url).await
    }

    pub async fn project(&self, host: &PersonalHostBridge) -> String {
        let folder = self.repo.to_str().unwrap().to_owned();
        let register = TaskAction::Register {
            folder,
            target: None,
        };
        command(host, "register", register).await.unwrap().id
    }

    /// Everyone's records, beside the Host.
    pub fn evidence(&self) -> EvidenceStore {
        let file = self.root.join("state/host/byok.sqlite");
        EvidenceStore::new(Arc::new(SqliteStore::open(&file).unwrap()), tenant())
    }

    pub fn tip(&self) -> String {
        git(&self.repo, &["rev-parse", "main"])
    }

    /// From now on Boki calls [`SHIM`] in place of Git.
    pub fn stand_before_git(&self) {
        let shim = self.root.join("bin/git");
        std::fs::create_dir(self.root.join("bin")).unwrap();
        write(&shim, SHIM);
        std::fs::set_permissions(&shim, Permissions::from_mode(0o755)).unwrap();
    }

    pub fn around(&self, when: &str, script: &str) {
        write(&self.root.join(when), script);
    }

    /// From now on nothing is in front of `git`, and the log is empty.
    pub fn calm(&self) {
        for file in ["before", "after", "log"] {
            let _ = std::fs::remove_file(self.root.join(file));
        }
    }

    pub fn worktrees(&self) -> usize {
        git(&self.repo, &["worktree", "list"]).lines().count()
    }

    /// As the delivery of a version does it.
    pub fn deliver(&self, version: &Candidate) {
        git(&self.repo, &["merge", "-q", "--ff-only", &version.commit]);
    }
}

pub async fn open(root: &Path, socket: &Path, gh: &Path, url: &str) -> Arc<PersonalHostBridge> {
    let config = PersonalHostConfig::new(root.join("state"), "boki-desktop", tenant())
        .without_local_agent()
        .with_code_socket(socket.to_owned())
        .with_github_cli(gh.to_owned())
        .with_user_environment(environment(root))
        .with_runtime_source(RuntimeSource::WorkerBinary(find_boki_worker_binary()))
        .with_runtime_executable("pi", find_pi_runtime_binary());
    let host = open_real_host(config);
    host.save_provider("local", "openai-chat", url, "test", KEY)
        .unwrap();
    host.bootstrap_host().await.unwrap();
    Arc::new(host)
}

pub async fn command(
    host: &PersonalHostBridge,
    request: &str,
    action: TaskAction,
) -> Result<TaskDone, TaskError> {
    let request = request.into();
    host.task_command(TaskCommand { request, action }).await
}

pub async fn create(
    host: &PersonalHostBridge,
    project: &str,
    title: &str,
    delivery: Option<&str>,
    calls: &[Value],
) -> TaskDone {
    let action = TaskAction::Create {
        project: project.into(),
        brief: Brief {
            title: title.into(),
            goal: doing(calls),
            delivery: delivery.map(Into::into),
            ..Brief::default()
        },
        source: None,
        parent: None,
    };
    command(host, title, action).await.unwrap()
}

/// The user writes another goal.
pub async fn edit(host: &PersonalHostBridge, task: &mut TaskDone, calls: &[Value]) {
    let brief = Brief {
        title: "Edited".into(),
        goal: doing(calls),
        ..Brief::default()
    };
    let action = TaskAction::Change {
        task: task.id.clone(),
        revision: task.revision,
        change: TaskChange::Edit(brief),
    };
    let request = format!("edit-{}", task.revision);
    *task = command(host, &request, action).await.unwrap();
}

pub fn check(name: &str, line: &str) -> Check {
    Check {
        name: name.into(),
        command: line.into(),
        limit_s: 60,
    }
}

pub async fn set(host: &PersonalHostBridge, project: &str, revision: u64, checks: Vec<Check>) {
    let rules = Rules {
        local_delivery: vec!["main".into()],
        checks,
        reviews: Some(Reviews::Needed {
            count: 1,
            other_model: false,
        }),
        ..Rules::default()
    };
    let action = TaskAction::Rules {
        project: project.into(),
        revision,
        rules,
    };
    let done = command(host, &format!("rules-{revision}"), action)
        .await
        .unwrap();
    assert_eq!(done.revision, revision + 1);
}

pub async fn inspect(host: &PersonalHostBridge, task: &TaskDone) -> Report {
    let report = host.manage(&task.id, task.revision, Action::Inspect).await;
    report.unwrap().unwrap()
}

/// Begins a run and says yes to all it asks, until it is over.
pub async fn attempt(host: &PersonalHostBridge, task: &TaskDone, action: Action) -> Report {
    let begun = host.manage(&task.id, task.revision, action).await;
    let begun = begun.unwrap().unwrap();
    assert_eq!(begun.phase, Phase::Preparing, "{begun:?}");
    end(host, task).await
}

pub async fn end(host: &PersonalHostBridge, task: &TaskDone) -> Report {
    until("the run is over", async || {
        approve(host).await;
        let report = inspect(host, task).await;
        (!report.phase.is_open()).then_some(report)
    })
    .await
}

pub async fn approve(host: &PersonalHostBridge) -> usize {
    let asks = host.snapshot().await.unwrap().pending_approvals;
    for ask in &asks {
        let (thread, id) = (&ask.thread_id, &ask.approval_id);
        host.decide_thread_approval(thread, id, true, "Approve")
            .await
            .unwrap();
    }
    asks.len()
}

pub async fn look(host: &PersonalHostBridge, task: &TaskDone) -> Work {
    host.work(&task.id, WorkAction::Look).await.unwrap()
}

/// The version that a run has just made.
pub async fn version(host: &PersonalHostBridge, task: &TaskDone, action: Action) -> Candidate {
    let report = attempt(host, task, action).await;
    assert_eq!(report.phase, Phase::Ended, "{report:?}");
    look(host, task).await.verdict.candidate.unwrap()
}

pub async fn check_it(
    host: &PersonalHostBridge,
    task: &TaskDone,
    version: &Candidate,
) -> Result<Work, TaskError> {
    let candidate = version.id.clone();
    host.work(&task.id, WorkAction::RunChecks { candidate })
        .await
}

/// Runs all checks that are missing, to the end.
pub async fn checked(host: &PersonalHostBridge, task: &TaskDone, version: &Candidate) -> Work {
    check_it(host, task, version).await.unwrap();
    rested(host, task).await
}

pub async fn rested(host: &PersonalHostBridge, task: &TaskDone) -> Work {
    until("the checks are over", async || {
        let work = look(host, task).await;
        work.checking.is_none().then_some(work)
    })
    .await
}

pub async fn send_back(
    host: &PersonalHostBridge,
    task: &TaskDone,
    request: &str,
    reason: &str,
) -> Work {
    let work = look(host, task).await;
    let action = WorkAction::SendBack {
        request: request.into(),
        candidate: work.verdict.candidate.clone().unwrap().id,
        reason: reason.into(),
        seen: work.seen(),
    };
    host.work(&task.id, action).await.unwrap()
}

/// Of each check its last result.
pub fn results(work: &Work) -> BTreeMap<String, (Outcome, Evidence)> {
    let results = work
        .basis
        .record
        .evidence()
        .filter_map(|(_, evidence)| match &evidence.fact {
            Fact::Check { check, outcome, .. } => {
                Some((check.clone(), (*outcome, evidence.clone())))
            }
            _ => None,
        });
    results.collect()
}

pub fn prompt(model: &Model) -> String {
    let requests = model.requests();
    let messages = requests.last().unwrap()["messages"]
        .as_array()
        .unwrap()
        .clone();
    let mut asked = messages.iter().filter(|it| it["role"] == "user");
    text(&asked.next_back().unwrap()["content"])
}

pub fn refused(result: Result<impl Sized, TaskError>) -> String {
    match result {
        Err(TaskError::Refused(why)) => why.to_owned(),
        Err(error) => panic!("{error:?}"),
        Ok(_) => panic!("it was not refused"),
    }
}

// --- Deliveries ---

pub fn handover(work: &Work) -> &Handover {
    work.handover.as_ref().unwrap()
}

/// What the button of a page that shows `work` does.
pub fn merge(work: &Work, request: &str) -> Option<Merge> {
    let preview = handover(work).preview.as_ref()?;
    Some(Merge {
        request: request.into(),
        expected: preview.now.clone()?,
        place: preview.place.clone(),
    })
}

pub fn accept(work: &Work, request: &str, merge: Option<Merge>) -> WorkAction {
    WorkAction::Accept {
        request: request.into(),
        candidate: work.verdict.candidate.clone().unwrap().id,
        shown: work.shown(),
        merge,
    }
}

pub fn accept_and_merge(work: &Work, n: u32) -> WorkAction {
    let merge = merge(work, &format!("merge-{n}"));
    assert!(merge.is_some());
    accept(work, &format!("accept-{n}"), merge)
}

pub async fn left_of(host: &PersonalHostBridge, task: &TaskDone) -> Leftover {
    until("the copy was looked at", async || {
        let left = handover(&look(host, task).await).leftover.clone().unwrap();
        (left != Leftover::Checking).then_some(left)
    })
    .await
}

// --- Reviewers ---

pub const PASS: &str = r#"{"verdict": "pass", "findings": []}"#;

pub fn finding(blocking: bool, problem: &str) -> Value {
    json!({"blocking": blocking, "problem": problem, "evidence": "a.txt:1", "advice": "Change it"})
}

pub fn says(verdict: &str, findings: &[Value]) -> String {
    json!({"verdict": verdict, "findings": findings}).to_string()
}

pub async fn ask(
    host: &PersonalHostBridge,
    task: &TaskDone,
    version: &Candidate,
) -> Result<Work, TaskError> {
    let candidate = version.id.clone();
    let action = WorkAction::AskReviews { candidate };
    host.work(&task.id, action).await
}

/// So many were sent to the model.
pub async fn asked(shop: &Shop, count: usize) -> Vec<Value> {
    until("the model is asked", async || {
        let questions = shop.model.questions();
        (questions.len() >= count).then_some(questions)
    })
    .await
}

/// Every seat of the task has an answer, or is known to get none.
pub async fn over(host: &PersonalHostBridge, task: &TaskDone) -> Work {
    until("the reviewers are done", async || {
        let work = look(host, task).await;
        let answers = reviews(&work).len();
        let seats: usize = work.basis.record.rounds().map(|it| it.seats.len()).sum();
        (work.reviewing.is_none() && answers == seats).then_some(work)
    })
    .await
}

pub fn reviews(work: &Work) -> Vec<(Opinion, Evidence, Worth)> {
    let judged = work.basis.record.evidence().zip(&work.verdict.evidence);
    let reviews = judged.filter_map(|((_, evidence), judged)| match &evidence.fact {
        Fact::Review { opinion, .. } => Some((opinion.clone(), evidence.clone(), judged.worth)),
        _ => None,
    });
    reviews.collect()
}

/// Also when a test fails.
struct Killed(std::process::Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Shop {
    /// Runs another Host for `task` until it is `there`, and kills it.
    pub async fn crash(
        &self,
        task: &TaskDone,
        candidate: Option<&Candidate>,
        there: impl Fn() -> bool,
    ) {
        let words = |path: &Path| path.to_str().unwrap().to_owned();
        let mut given = vec![
            words(&self.root),
            words(&self.code.socket()),
            words(&self.code.gh()),
            self.url.clone(),
            task.id.clone(),
            task.revision.to_string(),
        ];
        given.extend(candidate.map(|it| it.id.clone()));
        let other = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "a_host_to_be_killed"])
            .env("BOKI_TEST_HOST", serde_json::to_string(&given).unwrap())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut other = Killed(other);
        until("the place to crash", async || {
            assert!(other.0.try_wait().unwrap().is_none(), "it ended by itself");
            there().then_some(())
        })
        .await;
    }
}

/// Writes a row as another version of Boki would.
pub async fn put(
    store: &SqliteStore,
    area: &str,
    key: &str,
    body: &Value,
    places: &[(&str, &str)],
) {
    let row = store.load_row(&tenant(), area, key).await.unwrap();
    let place = |(index, group): &(&str, &str)| Place {
        index: (*index).into(),
        group: (*group).into(),
        at: 0,
    };
    let row = RowChange {
        area: area.into(),
        key: key.into(),
        expected: row.map(|row| row.revision),
        body: body.to_string(),
        places: places.iter().map(place).collect(),
        wake: None,
    };
    write_rows(store, &tenant(), vec![], vec![row])
        .await
        .unwrap();
}
