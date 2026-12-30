//! Accepting a version and merging it into the user's local branch, at the boundary of the Host: real
//! repositories, a script in front of `git`, and stand-ins for `hc`, GitHub and the model.
#![cfg(target_os = "macos")]

mod common;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use boki_app::bridge::{PersonalHostBridge, PersonalHostConfig, RuntimeSource};
use boki_app::delivery::{Blocked, BranchNow, FolderNow, Keep, Outcome, Place, Verdict};
use boki_app::managed::{Action, Handover, Leftover, Merge, Phase, Work, WorkAction};
use boki_app::tasks::{
    Agent, Brief, By, Check, Column, Entry, EvidenceStore, HostStep, Lapse, Missing, Reviews,
    Rules, Stage, Step, Submission, TaskAction, TaskChange, TaskCommand, TaskDone, TaskError,
    TaskQuery, Worth,
};
use byok_kernel::TenantId;
use byok_store::SqliteStore;
use common::code::CodeFixture;
use common::host::{find_boki_worker_binary, find_pi_runtime_binary, open_real_host};
use common::model::Model;
use serde_json::json;
use tempfile::TempDir;

/// `before` and `after` are pieces of shell that a test writes. In them `$PPID` is Boki.
const SHIM: &str = r#"#!/bin/sh
here=${0%/bin/git}
printf '%s\n' "$*" >> "$here/log"
[ -f "$here/before" ] && . "$here/before"
/usr/bin/git "$@"
code=$?
[ -f "$here/after" ] && . "$here/after"
exit $code
"#;

/// A Git command waits until the test lets it go.
const HOLD: &str = r#"case "$*" in *read-tree\ -m*) touch "$here/held"; n=0
    until [ -e "$here/go" ] || [ $n = 1000 ]; do sleep 0.02; n=$((n + 1)); done;; esac"#;

struct Shop {
    code: CodeFixture,
    url: String,
    _model: Model,
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
}

fn tenant() -> TenantId {
    TenantId::new("tenant-boki").unwrap()
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap().as_millis() as u64
}

/// What Boki and Git see: nothing of whoever runs the test.
fn environment(root: &Path) -> BTreeMap<OsString, OsString> {
    let home = root.to_str().unwrap();
    [
        ("HOME", home),
        ("XDG_CONFIG_HOME", home),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
        ("PATH", &format!("{home}/bin:/usr/bin:/bin:/usr/sbin:/sbin")),
    ]
    .map(|(name, value)| (name.into(), value.into()))
    .into()
}

fn git(folder: &Path, arguments: &[&str]) -> String {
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

fn write(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn commit(folder: &Path, message: &str) -> String {
    git(folder, &["add", "."]);
    git(folder, &["commit", "-q", "-m", message]);
    git(folder, &["rev-parse", "HEAD"])
}

async fn until<T>(what: &str, mut look: impl AsyncFnMut() -> Option<T>) -> T {
    let looking = async {
        loop {
            if let Some(found) = look().await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };
    let found = tokio::time::timeout(Duration::from_secs(60), looking).await;
    found.unwrap_or_else(|_| panic!("never: {what}"))
}

impl Shop {
    async fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("shop");
        for folder in [&repo, &root.join("bin")] {
            fs::create_dir(folder).unwrap();
        }
        let shim = root.join("bin/git");
        write(&shim, SHIM);
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        write(&repo.join("price.txt"), "1\n");
        write(&repo.join("notes.txt"), "notes\n");
        write(&repo.join(".gitignore"), "ignored/\n");
        let base = commit(&repo, "base");
        let code = CodeFixture::new();
        code.connect(&repo, "sample/shop");
        code.set_sha(&base);
        let model = Model::default();
        let url = model.serve().await;
        Self {
            code,
            url,
            _model: model,
            _tmp: tmp,
            root,
            repo,
        }
    }

    async fn open(&self) -> Arc<PersonalHostBridge> {
        open(&self.root, &self.code.socket(), &self.code.gh(), &self.url).await
    }

    fn tip(&self) -> String {
        git(&self.repo, &["rev-parse", "main"])
    }

    fn status(&self) -> String {
        git(&self.repo, &["status", "--porcelain"])
    }

    fn around(&self, when: &str, script: &str) {
        write(&self.root.join(when), script);
    }

    /// From now on nothing is in front of `git`, and the log is empty.
    fn calm(&self) {
        for file in ["before", "after", "log"] {
            let _ = fs::remove_file(self.root.join(file));
        }
    }

    /// The commands since [`Self::calm`] that move a branch or write its files.
    fn writes(&self) -> usize {
        let log = fs::read_to_string(self.root.join("log")).unwrap_or_default();
        let moves = |line: &&str| line.contains("update-ref") || line.contains("read-tree -m");
        log.lines().filter(moves).count()
    }

    /// A commit on `main` as it is now, as the run of an agent leaves it.
    fn work(&self, file: &str, content: &str) -> (String, String) {
        let base = self.tip();
        let copy = self.root.join("elsewhere");
        let folder = copy.to_str().unwrap();
        git(
            &self.repo,
            &["worktree", "add", "-q", "--detach", folder, &base],
        );
        write(&copy.join(file), content);
        let made = commit(&copy, file);
        git(&self.repo, &["worktree", "remove", "--force", folder]);
        (base, made)
    }

    /// A task whose version has passed all that the project asks for.
    async fn ready(&self, host: &PersonalHostBridge, title: &str, file: &str) -> TaskDone {
        let project = project(host, self).await;
        let task = create(host, &project, title, Some("main"), "").await;
        self.put_up(host, &task, file).await;
        task
    }

    async fn put_up(&self, host: &PersonalHostBridge, task: &TaskDone, file: &str) -> Work {
        let (base, commit) = self.work(file, "new\n");
        let work = look(host, task).await;
        let submission = Submission {
            attempt: work.basis.record.attempt(),
            replaces: work
                .basis
                .record
                .candidates()
                .next_back()
                .map(|it| it.id.clone()),
            base: base.clone(),
            commit,
            told: work.basis.record.revision(),
            implementers: vec![By::Agent(Agent {
                id: "boki".into(),
                run: "run-1".into(),
                model: None,
            })],
            limits: String::new(),
        };
        let facts = work.basis.facts(Some(base), now()).unwrap();
        let store = Arc::new(SqliteStore::open(&self.root.join("state/host/byok.sqlite")).unwrap());
        let kept = EvidenceStore::new(store, tenant())
            .host(
                &format!("made-{file}"),
                HostStep::Submit(submission),
                &facts,
            )
            .await;
        kept.unwrap();
        checked(host, task).await
    }

    /// Lets another Boki accept and merge, until the script in front of `git` kills it.
    fn crash(&self, task: &TaskDone) {
        let words = |path: &Path| path.to_str().unwrap().to_owned();
        let given = json!([
            words(&self.root),
            words(&self.code.socket()),
            words(&self.code.gh()),
            self.url,
            task.id,
        ]);
        let ended = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "a_host_to_be_killed"])
            .env("BOKI_TEST_HOST", given.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(ended.code(), None, "Boki was killed");
        self.calm();
    }
}

async fn open(root: &Path, socket: &Path, gh: &Path, url: &str) -> Arc<PersonalHostBridge> {
    let config = PersonalHostConfig::new(root.join("state"), "boki-desktop", tenant())
        .without_local_agent()
        .with_code_socket(socket.to_owned())
        .with_github_cli(gh.to_owned())
        .with_user_environment(environment(root))
        .with_runtime_source(RuntimeSource::WorkerBinary(find_boki_worker_binary()))
        .with_runtime_executable("pi", find_pi_runtime_binary());
    let host = open_real_host(config);
    host.save_provider("local", "openai-chat", url, "test", "sk-task-delivery")
        .unwrap();
    host.bootstrap_host().await.unwrap();
    Arc::new(host)
}

async fn command(
    host: &PersonalHostBridge,
    request: &str,
    action: TaskAction,
) -> Result<TaskDone, TaskError> {
    let request = request.into();
    host.task_command(TaskCommand { request, action }).await
}

/// One check that always passes, and no review.
fn rules() -> Rules {
    Rules {
        checks: vec![Check {
            name: "ok".into(),
            command: "true".into(),
            limit_s: 60,
        }],
        reviews: Some(Reviews::Waived {
            ground: "Only a test".into(),
        }),
        ..Rules::default()
    }
}

async fn set(host: &PersonalHostBridge, project: &str, revision: u64, rules: Rules) {
    let action = TaskAction::Rules {
        project: project.into(),
        revision,
        rules,
    };
    let request = format!("rules-{revision}");
    command(host, &request, action).await.unwrap();
}

async fn project(host: &PersonalHostBridge, shop: &Shop) -> String {
    let register = TaskAction::Register {
        folder: shop.repo.to_str().unwrap().to_owned(),
        target: None,
    };
    let project = command(host, "register", register).await.unwrap().id;
    if host.project_rules(&project).await.unwrap().is_none() {
        set(host, &project, 0, rules()).await;
    }
    project
}

async fn create(
    host: &PersonalHostBridge,
    project: &str,
    title: &str,
    delivery: Option<&str>,
    goal: &str,
) -> TaskDone {
    let action = TaskAction::Create {
        project: project.into(),
        brief: Brief {
            title: title.into(),
            goal: goal.into(),
            delivery: delivery.map(Into::into),
            ..Brief::default()
        },
        source: None,
        parent: None,
    };
    command(host, title, action).await.unwrap()
}

async fn change(host: &PersonalHostBridge, task: &TaskDone, change: TaskChange) -> TaskDone {
    try_change(host, task, change).await.unwrap()
}

async fn try_change(
    host: &PersonalHostBridge,
    task: &TaskDone,
    change: TaskChange,
) -> Result<TaskDone, TaskError> {
    let revision = task.revision;
    let task = task.id.clone();
    let request = format!("change-{revision}-{change:?}").replace(' ', "-");
    let request = request.chars().filter(char::is_ascii_graphic).take(100);
    let action = TaskAction::Change {
        task,
        revision,
        change,
    };
    command(host, &request.collect::<String>(), action).await
}

async fn look(host: &PersonalHostBridge, task: &TaskDone) -> Work {
    host.work(&task.id, WorkAction::Look).await.unwrap()
}

async fn checked(host: &PersonalHostBridge, task: &TaskDone) -> Work {
    let candidate = look(host, task).await.verdict.candidate.unwrap().id;
    let run = WorkAction::RunChecks { candidate };
    host.work(&task.id, run).await.unwrap();
    until("the checks are over", async || {
        let work = look(host, task).await;
        work.checking.is_none().then_some(work)
    })
    .await
}

fn handover(work: &Work) -> &Handover {
    work.handover.as_ref().unwrap()
}

fn outcome(work: &Work) -> Outcome {
    handover(work).last.as_ref().unwrap().outcome
}

/// What the button of a page that shows `work` does.
fn merge(work: &Work, request: &str) -> Option<Merge> {
    let preview = handover(work).preview.as_ref()?;
    Some(Merge {
        request: request.into(),
        expected: preview.now.clone()?,
        place: preview.place.clone(),
    })
}

fn accept(work: &Work, request: &str, merge: Option<Merge>) -> WorkAction {
    WorkAction::Accept {
        request: request.into(),
        candidate: work.verdict.candidate.clone().unwrap().id,
        shown: work.shown(),
        merge,
    }
}

fn accept_and_merge(work: &Work, n: u32) -> WorkAction {
    let merge = merge(work, &format!("merge-{n}"));
    assert!(merge.is_some());
    accept(work, &format!("accept-{n}"), merge)
}

fn only_merge(work: &Work, request: &str) -> WorkAction {
    WorkAction::Merge {
        candidate: work.verdict.candidate.clone().unwrap().id,
        shown: work.shown(),
        merge: merge(work, request).unwrap(),
    }
}

async fn press(
    host: &PersonalHostBridge,
    task: &TaskDone,
    action: WorkAction,
) -> Result<Work, TaskError> {
    host.work(&task.id, action).await
}

async fn column(host: &PersonalHostBridge, task: &TaskDone) -> Column {
    let query = TaskQuery {
        limit: 50,
        ..TaskQuery::default()
    };
    let board = host.tasks(query).await.unwrap();
    let state = board
        .tasks
        .iter()
        .find(|it| it.id == task.id)
        .unwrap()
        .state;
    let (phase, stage) = (board.phases.get(&task.id), board.stages.get(&task.id));
    Column::of(state, phase.copied(), stage.copied())
}

fn commit_of(work: &Work) -> String {
    work.verdict.candidate.clone().unwrap().commit
}

fn acceptances(work: &Work) -> usize {
    let entries = work.basis.record.entries.iter();
    entries
        .filter(|it| matches!(it.entry, Entry::Accepted(_)))
        .count()
}

fn is_stale(result: Result<Work, TaskError>) {
    assert!(matches!(result, Err(TaskError::Stale)), "{result:?}");
}

const DELIVERED: Outcome = Outcome::Delivered {
    folder: FolderNow::Candidate,
    found: false,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_press_accepts_and_merges_and_the_next_task_goes_on_from_there() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = project(&host, &shop).await;
    let first = create(
        &host,
        &project,
        "First",
        Some("main"),
        &goal("echo new >a.txt"),
    )
    .await;
    run(&host, &first).await;
    let work = checked(&host, &first).await;
    let preview = handover(&work).preview.clone().unwrap();
    assert_eq!(
        (
            preview.verdict,
            &*preview.branch,
            preview.change.unwrap().commits
        ),
        (Verdict::Ready, "main", 1)
    );
    let place = Place {
        folder: shop.repo.to_str().unwrap().into(),
        linked: false,
    };
    assert_eq!(preview.place, Some(place));
    assert_eq!(column(&host, &first).await, Column::Review);

    let done = press(&host, &first, accept_and_merge(&work, 1))
        .await
        .unwrap();
    assert_eq!(
        (done.verdict.stage, outcome(&done)),
        (Stage::Finished, DELIVERED)
    );
    assert_eq!(done.verdict.steps, []);
    assert_eq!(done.verdict.missing, []);
    let last = handover(&done).last.clone().unwrap();
    assert_eq!(
        (&*last.request, &*last.acceptance, &last.task),
        ("merge-1", "accept-1", &first.id)
    );
    assert_eq!(shop.tip(), commit_of(&work));
    assert_eq!(read(&shop.repo.join("a.txt")), "new\n");
    assert_eq!(shop.status(), "");
    assert_eq!(column(&host, &first).await, Column::Done);

    // GitHub still has the old commit, and nobody pushed.
    let second = create(
        &host,
        &project,
        "Second",
        Some("main"),
        &goal("echo new >b.txt"),
    )
    .await;
    run(&host, &second).await;
    let work = checked(&host, &second).await;
    assert_eq!(work.verdict.candidate.as_ref().unwrap().base, shop.tip());
    let done = press(&host, &second, accept_and_merge(&work, 2))
        .await
        .unwrap();
    assert_eq!(done.verdict.stage, Stage::Finished);
    assert!(shop.repo.join("a.txt").exists() && shop.repo.join("b.txt").exists());
    assert_eq!(git(&shop.repo, &["for-each-ref", "refs/remotes"]), "");
    assert!(!read(&shop.root.join("log")).contains("push"));

    // Others build on it, and the rules change. It stays done, and nothing can undo it.
    write(&shop.repo.join("c.txt"), "c");
    commit(&shop.repo, "by hand");
    for task in [&first, &second] {
        let evidence = look(&host, task).await.verdict.evidence;
        assert!(evidence.iter().all(|it| it.worth == Worth::Counts));
    }
    let mut more = rules();
    more.checks[0].command = "true # again".into();
    set(&host, &work.basis.project.id, 1, more).await;
    for task in [&first, &second] {
        let work = look(&host, task).await;
        assert_eq!(
            (work.verdict.stage, &work.verdict.missing[..]),
            (Stage::Finished, &[][..])
        );
        assert_eq!(work.verdict.accepted.as_ref().unwrap().lapsed, None);
        assert_eq!(column(&host, task).await, Column::Done);
        let back = WorkAction::SendBack {
            request: "back".into(),
            candidate: work.verdict.candidate.clone().unwrap().id,
            reason: String::new(),
            seen: work.seen(),
        };
        let back = press(&host, task, back).await;
        assert!(matches!(back, Err(TaskError::Refused(_))), "{back:?}");
    }
    host.shutdown().await;
    drop(host);

    // Also for the next Boki, without `hc`, GitHub or a Git that answers.
    shop.code.state("offline");
    shop.around("before", "exit 128");
    let host = shop.open().await;
    let work = look(&host, &first).await;
    assert_eq!(work.verdict.stage, Stage::Finished);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_accepted_version_waits_and_only_what_still_holds_is_merged() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "a.txt").await;
    let base = shop.tip();
    let work = press(
        &host,
        &task,
        accept(&look(&host, &task).await, "accept-1", None),
    )
    .await
    .unwrap();
    assert_eq!(work.verdict.stage, Stage::ToDeliver);
    assert!(work.verdict.allows(Step::Deliver) && handover(&work).last.is_none());
    assert_eq!(shop.tip(), base);

    // Without GitHub nothing new begins.
    shop.code.state("offline");
    let press_it =
        async |work: &Work, request: &str| press(&host, &task, only_merge(work, request)).await;
    let offline = press_it(&work, "merge-1").await;
    assert!(
        matches!(offline, Err(TaskError::Dependency(_))),
        "{offline:?}"
    );
    assert_eq!(look(&host, &task).await.verdict.stage, Stage::ToDeliver);
    shop.code.state("ok");

    // Nor for a task that rests.
    let paused = TaskChange::Pause {
        reason: String::new(),
    };
    let task = change(&host, &task, paused).await;
    let resting = look(&host, &task).await;
    assert_eq!(resting.verdict.accepted.as_ref().unwrap().lapsed, None);
    let resting = WorkAction::Merge {
        candidate: resting.verdict.candidate.clone().unwrap().id,
        shown: resting.shown(),
        merge: Merge {
            request: "merge-0".into(),
            expected: base.clone(),
            place: handover(&work).preview.as_ref().unwrap().place.clone(),
        },
    };
    let resting = press(&host, &task, resting).await;
    assert!(matches!(resting, Err(TaskError::Refused(_))), "{resting:?}");
    let task = change(&host, &task, TaskChange::Resume).await;
    let press_it =
        async |work: &Work, request: &str| press(&host, &task, only_merge(work, request)).await;
    let work = look(&host, &task).await;

    // The rules change behind the page. It says so, and once that is seen the acceptance has lapsed.
    let project = work.basis.project.id.clone();
    let mut other = rules();
    other.checks[0].command = "true # again".into();
    set(&host, &project, 1, other).await;
    is_stale(press_it(&work, "merge-2").await);
    let lapsed = look(&host, &task).await;
    let why = lapsed.verdict.accepted.as_ref().unwrap().lapsed;
    assert_eq!(
        (lapsed.verdict.stage, why),
        (Stage::Verifying, Some(Lapse::OtherPolicy))
    );
    let again = WorkAction::Merge {
        candidate: lapsed.verdict.candidate.clone().unwrap().id,
        shown: lapsed.shown(),
        merge: merge(&work, "merge-3").unwrap(),
    };
    let again = press(&host, &task, again).await;
    assert!(matches!(again, Err(TaskError::Refused(_))), "{again:?}");
    assert_eq!((shop.tip(), shop.writes()), (base, 0));

    // Accepted again under the rules of now.
    let work = checked(&host, &task).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    let work = press(&host, &task, accept(&work, "accept-2", None))
        .await
        .unwrap();
    let done = press_it(&work, "merge-4").await.unwrap();
    assert_eq!(
        (done.verdict.stage, outcome(&done)),
        (Stage::Finished, DELIVERED)
    );
    assert_eq!(
        handover(&done).last.as_ref().unwrap().acceptance,
        "accept-2"
    );
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_changed_since_the_page_was_drawn_stops_the_press() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "a.txt").await;
    let project = project(&host, &shop).await;
    let base = shop.tip();

    // Fewer rules would pass, too. But the user hasn't seen them.
    let seen = look(&host, &task).await;
    let longer = Rules {
        valid_ms: Some(1_000_000),
        ..rules()
    };
    set(&host, &project, 1, longer).await;
    is_stale(press(&host, &task, accept_and_merge(&seen, 1)).await);

    // Another goal.
    let seen = look(&host, &task).await;
    let brief = Brief {
        goal: "Something else".into(),
        ..seen.basis.task.brief.clone()
    };
    let task = change(&host, &task, TaskChange::Edit(brief)).await;
    is_stale(press(&host, &task, accept_and_merge(&seen, 2)).await);

    // Another result of a check, although it says the same.
    let mut others = rules();
    others.checks[0].command = "true # other".into();
    set(&host, &project, 2, others).await;
    let work = checked(&host, &task).await;
    let mut before = accept_and_merge(&work, 3);
    if let WorkAction::Accept { shown, .. } = &mut before {
        shown.seen.record -= 1;
    }
    is_stale(press(&host, &task, before).await);

    // The branch.
    let seen = look(&host, &task).await;
    write(&shop.repo.join("c.txt"), "c");
    let moved = commit(&shop.repo, "by hand");
    let late = press(&host, &task, accept_and_merge(&seen, 4)).await;
    assert!(matches!(late, Err(TaskError::Refused(_))), "{late:?}");
    let work = look(&host, &task).await;
    assert_eq!(acceptances(&work), 0);
    assert!(
        work.verdict
            .missing
            .contains(&Missing::TargetMoved { to: moved.clone() })
    );
    git(&shop.repo, &["reset", "-q", "--hard", &base]);

    // Only the folder of the branch: the acceptance stays, and nothing is written there.
    let seen = look(&host, &task).await;
    git(&shop.repo, &["checkout", "-q", "-b", "mine"]);
    let work = press(&host, &task, accept_and_merge(&seen, 5))
        .await
        .unwrap();
    let why = Outcome::Refused {
        why: Blocked::PlaceChanged,
    };
    assert_eq!((acceptances(&work), outcome(&work)), (1, why));
    assert_eq!((work.verdict.stage, shop.tip()), (Stage::ToDeliver, base));
    assert_eq!(shop.writes(), 0);
    // The page shows the new place, and pressing again is enough.
    assert_eq!(handover(&work).preview.as_ref().unwrap().place, None);
    let done = press(&host, &task, only_merge(&work, "merge-6"))
        .await
        .unwrap();
    let nowhere = Outcome::Delivered {
        folder: FolderNow::NotCheckedOut,
        found: false,
    };
    assert_eq!(outcome(&done), nowhere);
    assert!(!shop.repo.join("a.txt").exists());
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rules_that_change_after_the_press_still_stop_the_write() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "a.txt").await;
    let project = project(&host, &shop).await;
    let work = look(&host, &task).await;
    // As another Boki that works on this repository. The press waits for it.
    let turn = fs::File::open(shop.repo.join(".git")).unwrap();
    turn.lock().unwrap();
    shop.calm();
    let pressed = {
        let (host, task, action) = (host.clone(), task.clone(), accept_and_merge(&work, 1));
        tokio::spawn(async move { press(&host, &task, action).await })
    };
    until("it is about to write", async || {
        handover(&look(&host, &task).await).merging.then_some(())
    })
    .await;
    let mut other = rules();
    other.checks[0].command = "true # again".into();
    set(&host, &project, 1, other).await;
    drop(turn);
    let refused = pressed.await.unwrap();
    let Err(TaskError::Execution(why)) = refused else {
        panic!("{refused:?}");
    };
    assert!(
        why.starts_with("Accepted, but not merged. Something changed"),
        "{why}"
    );
    let work = look(&host, &task).await;
    assert_eq!((acceptances(&work), shop.writes()), (1, 0));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uncommitted_changes_of_the_user_stay_and_stop_the_merge() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "price.txt").await;
    let base = shop.tip();
    // A file that the version changes, one that it doesn't, and one that Git doesn't know.
    let seen = look(&host, &task).await;
    write(&shop.repo.join("price.txt"), "mine\n");
    let work = press(&host, &task, accept_and_merge(&seen, 1))
        .await
        .unwrap();
    let dirty = Outcome::Refused {
        why: Blocked::Dirty,
    };
    assert_eq!((acceptances(&work), outcome(&work)), (1, dirty));
    let preview = handover(&work).preview.clone().unwrap();
    assert_eq!(preview.verdict, Verdict::Blocked(Blocked::Dirty));
    assert_eq!(preview.files, [PathBuf::from("price.txt")]);
    assert_eq!(
        (read(&shop.repo.join("price.txt")), shop.tip()),
        ("mine\n".into(), base)
    );

    git(&shop.repo, &["checkout", "-q", "price.txt"]);
    write(&shop.repo.join("notes.txt"), "mine\n");
    let work = look(&host, &task).await;
    let preview = handover(&work).preview.clone().unwrap();
    assert_eq!(preview.verdict, Verdict::Blocked(Blocked::Dirty));
    assert_eq!(preview.files, [PathBuf::from("notes.txt")]);

    git(&shop.repo, &["checkout", "-q", "notes.txt"]);
    write(&shop.repo.join("todo.txt"), "mine\n");
    let work = look(&host, &task).await;
    let done = press(&host, &task, only_merge(&work, "merge-2"))
        .await
        .unwrap();
    assert_eq!(outcome(&done), DELIVERED);
    assert_eq!(read(&shop.repo.join("todo.txt")), "mine\n");
    assert_eq!(read(&shop.repo.join("price.txt")), "new\n");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_in_another_worktree_is_updated_there() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "a.txt").await;
    git(&shop.repo, &["checkout", "-q", "-b", "mine"]);
    let other = shop.root.join("other");
    let folder = other.to_str().unwrap();
    git(&shop.repo, &["worktree", "add", "-q", folder, "main"]);
    let work = look(&host, &task).await;
    let place = Place {
        folder: folder.into(),
        linked: true,
    };
    assert_eq!(handover(&work).preview.as_ref().unwrap().place, Some(place));
    let done = press(&host, &task, accept_and_merge(&work, 1))
        .await
        .unwrap();
    assert_eq!(outcome(&done), DELIVERED);
    assert!(other.join("a.txt").exists() && !shop.repo.join("a.txt").exists());
    assert_eq!(git(&other, &["status", "--porcelain"]), "");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_press_and_a_second_window_write_nothing_more() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "a.txt").await;
    let other = shop.ready(&host, "Other", "b.txt").await;
    let work = look(&host, &task).await;
    shop.calm();
    shop.around("before", HOLD);
    let first = {
        let (host, task, action) = (host.clone(), task.clone(), accept_and_merge(&work, 1));
        tokio::spawn(async move { press(&host, &task, action).await })
    };
    let held = shop.root.join("held");
    until("it writes", async || held.exists().then_some(())).await;

    // The same press again, a press in another window, and what would pull the task away.
    let same = press(&host, &task, accept_and_merge(&work, 1))
        .await
        .unwrap();
    assert!(handover(&same).merging, "{same:?}");
    assert_eq!(
        (same.verdict.stage, &same.verdict.steps[..]),
        (Stage::ToDeliver, &[][..])
    );
    is_stale(press(&host, &task, accept_and_merge(&work, 2)).await);
    let edit = TaskChange::Pause {
        reason: String::new(),
    };
    let edit = try_change(&host, &task, edit).await;
    assert!(matches!(edit, Err(TaskError::Refused(_))), "{edit:?}");
    let back = WorkAction::SendBack {
        request: "back".into(),
        candidate: same.verdict.candidate.clone().unwrap().id,
        reason: String::new(),
        seen: same.seen(),
    };
    let back = press(&host, &task, back).await;
    assert!(matches!(back, Err(TaskError::Refused(_))), "{back:?}");

    // Other tasks go on, and see what is in the way.
    let waits = look(&host, &other).await;
    assert_eq!(handover(&waits).waits_for.as_ref().unwrap().id, task.id);
    let moved = TaskChange::Pause {
        reason: String::new(),
    };
    let moved = change(&host, &other, moved);
    let moved = tokio::time::timeout(Duration::from_secs(10), moved).await;
    moved.expect("nobody holds the gate");

    write(&shop.root.join("go"), "");
    let done = first.await.unwrap().unwrap();
    assert_eq!(
        (done.verdict.stage, outcome(&done)),
        (Stage::Finished, DELIVERED)
    );
    let again = press(&host, &task, accept_and_merge(&work, 1))
        .await
        .unwrap();
    assert_eq!(
        (again.verdict.stage, acceptances(&again)),
        (Stage::Finished, 1)
    );
    is_stale(press(&host, &task, accept_and_merge(&work, 3)).await);
    // One move of the branch, and one update of the files.
    assert_eq!(shop.writes(), 2);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn work_without_a_target_is_done_once_it_is_accepted() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = project(&host, &shop).await;
    let task = create(&host, &project, "Task", None, &goal("echo a >a.txt")).await;
    run(&host, &task).await;
    let work = checked(&host, &task).await;
    assert_eq!(
        (work.verdict.stage, &work.handover),
        (Stage::ToAccept, &None)
    );
    let base = shop.tip();
    let done = press(&host, &task, accept(&work, "accept-1", None))
        .await
        .unwrap();
    assert_eq!((done.verdict.stage, done.handover), (Stage::Finished, None));
    assert_eq!(
        (column(&host, &task).await, shop.tip()),
        (Column::Done, base)
    );
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_user_merged_by_hand_is_noted_and_not_written_again() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "a.txt").await;
    let work = look(&host, &task).await;
    press(&host, &task, accept(&work, "accept-1", None))
        .await
        .unwrap();
    git(&shop.repo, &["merge", "-q", "--ff-only", &commit_of(&work)]);
    write(&shop.repo.join("c.txt"), "c");
    let on_top = commit(&shop.repo, "on top");
    // The button that the page had before would be about another branch.
    is_stale(press(&host, &task, only_merge(&work, "merge-0")).await);
    let old = merge(&work, "merge-1").unwrap();

    let work = look(&host, &task).await;
    assert_eq!(
        (work.verdict.stage, &work.verdict.missing[..]),
        (Stage::ToDeliver, &[][..])
    );
    let preview = handover(&work).preview.clone().unwrap();
    assert_eq!(
        (preview.verdict, preview.now),
        (Verdict::UpToDate, Some(on_top.clone()))
    );
    let base = WorkAction::Merge {
        candidate: work.verdict.candidate.clone().unwrap().id,
        shown: work.shown(),
        merge: old,
    };
    let base = press(&host, &task, base).await;
    assert!(matches!(base, Err(TaskError::Refused(_))), "{base:?}");
    shop.calm();
    let done = press(&host, &task, only_merge(&work, "merge-2"))
        .await
        .unwrap();
    let found = Outcome::Delivered {
        folder: FolderNow::Candidate,
        found: true,
    };
    assert_eq!(
        (done.verdict.stage, outcome(&done)),
        (Stage::Finished, found)
    );
    assert_eq!((shop.tip(), shop.writes()), (on_top, 0));

    // An acceptance of another goal isn't enough for that, either.
    let task = shop.ready(&host, "Other", "b.txt").await;
    let work = look(&host, &task).await;
    press(&host, &task, accept(&work, "accept-3", None))
        .await
        .unwrap();
    git(&shop.repo, &["merge", "-q", "--ff-only", &commit_of(&work)]);
    let brief = Brief {
        goal: "Something else".into(),
        ..work.basis.task.brief.clone()
    };
    let task = change(&host, &task, TaskChange::Edit(brief)).await;
    let work = look(&host, &task).await;
    let why = work.verdict.accepted.as_ref().unwrap().lapsed;
    assert_eq!(why, Some(Lapse::OtherBrief));
    let lapsed = WorkAction::Merge {
        candidate: work.verdict.candidate.clone().unwrap().id,
        shown: work.shown(),
        merge: Merge {
            request: "merge-3".into(),
            // Not the base, as for every version that is there already.
            expected: shop.tip(),
            place: None,
        },
    };
    let lapsed = press(&host, &task, lapsed).await;
    assert!(matches!(lapsed, Err(TaskError::Refused(_))), "{lapsed:?}");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_was_merged_by_hand_and_taken_back_is_not_done() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "a.txt").await;
    let made = commit_of(&look(&host, &task).await);
    git(&shop.repo, &["merge", "-q", "--ff-only", &made]);
    git(&shop.repo, &["revert", "--no-edit", &made]);
    let to = shop.tip();
    let work = look(&host, &task).await;
    assert_eq!(work.verdict.missing[0], Missing::TargetMoved { to });
    assert!(!work.verdict.allows(Step::Accept));
    // It is there again, and more on top of it.
    git(&shop.repo, &["revert", "--no-edit", "HEAD"]);
    write(&shop.repo.join("a.txt"), "newer\n");
    commit(&shop.repo, "newer");
    let work = look(&host, &task).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    let done = press(&host, &task, accept_and_merge(&work, 1))
        .await
        .unwrap();
    assert_eq!(done.verdict.stage, Stage::Finished);
    assert_eq!(read(&shop.repo.join("a.txt")), "newer\n");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_was_merged_by_hand_stays_so_when_a_part_changes_later() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = project(&host, &shop).await;
    let line = goal("echo a >a.txt; echo b >b.txt");
    let task = create(&host, &project, "Task", Some("main"), &line).await;
    run(&host, &task).await;
    let work = checked(&host, &task).await;
    press(&host, &task, accept(&work, "accept-1", None))
        .await
        .unwrap();
    git(&shop.repo, &["merge", "-q", "--ff-only", &commit_of(&work)]);
    write(&shop.repo.join("c.txt"), "c");
    commit(&shop.repo, "on top");
    let work = look(&host, &task).await;
    assert!(!handover(&work).changed_later);
    git(&shop.repo, &["mv", "a.txt", "other.txt"]);
    commit(&shop.repo, "another name");
    let work = look(&host, &task).await;
    assert_eq!(work.verdict.accepted.as_ref().unwrap().lapsed, None);
    assert!(handover(&work).changed_later);
    let done = press(&host, &task, only_merge(&work, "merge-1"))
        .await
        .unwrap();
    assert_eq!(done.verdict.stage, Stage::Finished);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_that_is_lost_after_the_write_is_not_called_unmerged() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "a.txt").await;
    let work = look(&host, &task).await;
    // The branch has moved, and nothing can be saved for longer than anyone waits.
    let database = shop.root.join("state/host/byok.sqlite");
    shop.around(
        "after",
        r#"case "$*" in *update-ref*) touch "$here/held"; until [ -e "$here/go" ]; do sleep 0.02; done;; esac"#,
    );
    let pressed = {
        let (host, task, action) = (host.clone(), task.clone(), accept_and_merge(&work, 1));
        tokio::spawn(async move { press(&host, &task, action).await })
    };
    let held = shop.root.join("held");
    until("the branch has moved", async || held.exists().then_some(())).await;
    let mut lock = Command::new("/usr/bin/sqlite3")
        .arg(&database)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = lock.stdin.as_mut().unwrap();
    input
        .write_all(b"BEGIN IMMEDIATE;\nSELECT 'locked';\n")
        .unwrap();
    let mut said = [0; 6];
    lock.stdout.as_mut().unwrap().read_exact(&mut said).unwrap();
    write(&shop.root.join("go"), "");
    let work = pressed.await.unwrap().unwrap();
    assert!(matches!(outcome(&work), Outcome::Unknown { .. }));
    assert_eq!((shop.tip(), acceptances(&work)), (commit_of(&work), 1));
    drop(lock.stdin.take());
    lock.wait().unwrap();
    let settle = WorkAction::Settle {
        request: "merge-1".into(),
    };
    let done = press(&host, &task, settle).await.unwrap();
    assert_eq!(done.verdict.stage, Stage::Finished);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_of_another_boki_does_not_stop_a_merge() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "a.txt").await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    let run = byok_store::runs::RowChange {
        area: "boki.code_run".into(),
        key: task.id.clone(),
        expected: None,
        body: json!({ "format": 99 }).to_string(),
        places: vec![],
        wake: None,
    };
    byok_store::runs::write_rows(&store, &tenant(), vec![], vec![run])
        .await
        .unwrap();
    let work = look(&host, &task).await;
    let done = press(&host, &task, accept_and_merge(&work, 1))
        .await
        .unwrap();
    assert_eq!(done.verdict.stage, Stage::Finished);
    host.shutdown().await;
}

// --- Crashes ---

/// The other process of the tests below.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a part of other tests"]
async fn a_host_to_be_killed() {
    let Ok(given) = std::env::var("BOKI_TEST_HOST") else {
        return;
    };
    let given: Vec<String> = serde_json::from_str(&given).unwrap();
    let path = |at: usize| Path::new(&given[at]);
    let host = open(path(0), path(1), path(2), &given[3]).await;
    let task = TaskDone {
        id: given[4].clone(),
        revision: 1,
        created: false,
    };
    let work = look(&host, &task).await;
    write(&path(0).join("pressed"), "");
    let done = press(&host, &task, accept_and_merge(&work, 1)).await;
    panic!("it lived on: {done:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_at_any_step_is_looked_at_and_never_repeated() {
    let expected = |folder| Outcome::NotDelivered {
        branch: BranchNow::Expected,
        folder,
    };
    let found = Outcome::Delivered {
        folder: FolderNow::Candidate,
        found: true,
    };
    // Boki reads the branch once for the acceptance, and once more for the merge.
    let accepted = r#"if [ -f "$here/pressed" ]; then case "$*" in *for-each-ref*)
        echo >> "$here/looks"; [ "$(wc -l < "$here/looks")" -ge 2 ] && kill -9 $PPID;; esac; fi"#;
    let steps = [
        ("before", accepted, None),
        (
            "before",
            r#"case "$*" in *update-ref*) kill -9 $PPID; exit 1;; esac"#,
            Some(expected(FolderNow::Expected)),
        ),
        (
            "after",
            r#"case "$*" in *read-tree\ -m*) kill -9 $PPID;; esac"#,
            Some(expected(FolderNow::Candidate)),
        ),
        (
            "after",
            r#"case "$*" in *update-ref*) kill -9 $PPID;; esac"#,
            Some(found),
        ),
    ];
    for (when, script, came_of_it) in steps {
        let shop = Shop::new().await;
        let host = shop.open().await;
        let task = shop.ready(&host, "Task", "a.txt").await;
        host.shutdown().await;
        drop(host);
        let base = shop.tip();
        shop.around(when, script);
        shop.crash(&task);

        // Looking at what was left needs neither `hc` nor GitHub.
        shop.code.state("offline");
        let host = shop.open().await;
        let work = until("it is settled", async || {
            let work = look(&host, &task).await;
            let last = handover(&work).last.as_ref();
            last.is_none_or(|it| it.outcome.is_settled())
                .then_some(work)
        })
        .await;
        let last = handover(&work).last.as_ref().map(|it| it.outcome);
        assert_eq!((acceptances(&work), last), (1, came_of_it), "{script}");
        assert_eq!(shop.writes(), 0, "{script}");
        shop.code.state("ok");
        if came_of_it == Some(found) {
            assert_eq!(
                (work.verdict.stage, shop.tip()),
                (Stage::Finished, commit_of(&work))
            );
        } else {
            assert_eq!((work.verdict.stage, shop.tip()), (Stage::ToDeliver, base));
            if came_of_it == Some(expected(FolderNow::Candidate)) {
                // The files are there already, and Boki doesn't touch what it finds in a folder.
                let preview = handover(&work).preview.as_ref().unwrap();
                assert_eq!(preview.verdict, Verdict::Blocked(Blocked::Dirty));
                git(&shop.repo, &["merge", "-q", "--ff-only", &commit_of(&work)]);
            }
            let work = look(&host, &task).await;
            let done = press(&host, &task, only_merge(&work, "merge-2"))
                .await
                .unwrap();
            assert_eq!(done.verdict.stage, Stage::Finished, "{script}");
            assert_eq!(shop.tip(), commit_of(&work));
        }
        assert_eq!(shop.status(), "");
        host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_stays_unknown_holds_the_branch_until_the_user_gives_up() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let task = shop.ready(&host, "Task", "a.txt").await;
    let other = shop.ready(&host, "Other", "b.txt").await;
    host.shutdown().await;
    drop(host);
    shop.around(
        "before",
        r#"case "$*" in *update-ref*) kill -9 $PPID; exit 1;; esac"#,
    );
    shop.crash(&task);
    // As from a Git command that crashed.
    let lock = shop.repo.join(".git/refs/heads/main.lock");
    write(&lock, "");
    let host = shop.open().await;
    let looked = until("somebody has looked", async || {
        let work = look(&host, &task).await;
        let locked = outcome(&work)
            == Outcome::Unknown {
                why: boki_app::delivery::Unclear::Locked,
            };
        (locked && !handover(&work).merging).then_some(work)
    })
    .await;
    assert_eq!(
        (looked.verdict.stage, &looked.verdict.steps[..]),
        (Stage::ToDeliver, &[][..])
    );
    let work = look(&host, &other).await;
    assert_eq!(handover(&work).waits_for.as_ref().unwrap().id, task.id);
    // Accepting that one is fine, and the page says why it isn't merged.
    let busy = press(&host, &other, accept_and_merge(&work, 2)).await;
    let Err(TaskError::Execution(why)) = busy else {
        panic!("{busy:?}");
    };
    assert!(why.starts_with("Accepted, but not merged."), "{why}");
    assert_eq!(acceptances(&look(&host, &other).await), 1);

    let request = || "merge-1".to_owned();
    // Of another task.
    is_stale(press(&host, &other, WorkAction::GiveUp { request: request() }).await);
    let settle = WorkAction::Settle { request: request() };
    let still = press(&host, &task, settle).await.unwrap();
    assert!(matches!(outcome(&still), Outcome::Unknown { .. }));
    let closed = WorkAction::GiveUp { request: request() };
    let closed = press(&host, &task, closed).await.unwrap();
    assert!(matches!(outcome(&closed), Outcome::Closed { .. }));
    assert_eq!(closed.verdict.stage, Stage::ToDeliver);
    fs::remove_file(&lock).unwrap();
    assert_eq!(shop.writes(), 0);
    let work = look(&host, &other).await;
    let done = press(&host, &other, only_merge(&work, "merge-3"))
        .await
        .unwrap();
    assert_eq!(done.verdict.stage, Stage::Finished);
    host.shutdown().await;
}

// --- The working copy of the run ---

/// The model of the tests runs it.
fn goal(line: &str) -> String {
    format!("[[calls]] {}", json!([["bash", { "command": line }]]))
}

async fn run(host: &PersonalHostBridge, task: &TaskDone) -> PathBuf {
    attempt(host, task, Action::Start).await
}

async fn attempt(host: &PersonalHostBridge, task: &TaskDone, action: Action) -> PathBuf {
    let begun = host.manage(&task.id, task.revision, action).await;
    begun.unwrap();
    let report = until("the run is over", async || {
        for ask in host.snapshot().await.unwrap().pending_approvals {
            let (thread, id) = (&ask.thread_id, &ask.approval_id);
            host.decide_thread_approval(thread, id, true, "Approve")
                .await
                .unwrap();
        }
        let report = host.manage(&task.id, task.revision, Action::Inspect).await;
        let report = report.unwrap().unwrap();
        (!report.phase.is_open()).then_some(report)
    })
    .await;
    assert_eq!(report.phase, Phase::Ended, "{report:?}");
    report.checkout.into()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_copy_of_a_run_goes_only_when_nothing_in_it_is_lost() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = project(&host, &shop).await;
    let its_own = "echo a >c.txt; git -c user.name=a -c user.email=a@a add c.txt; \
                   git -c user.name=a -c user.email=a@a commit -q -m mine";
    for (n, line, kept) in [
        (1, "echo a >a.txt; echo 2 >price.txt; rm notes.txt", None),
        (
            2,
            "echo b >b.txt; mkdir ignored; echo key >ignored/key",
            Some(Keep::Ignored),
        ),
        // Commits of the agent are nowhere else.
        (3, its_own, Some(Keep::NotInCandidate)),
        // Nor is what it staged before it went on.
        (
            4,
            "echo a >d.txt; git add d.txt; echo b >d.txt",
            Some(Keep::NotInCandidate),
        ),
        // Only the name is staged, and the version has the file.
        (5, "echo e >e.txt; git add -N e.txt", None),
    ] {
        let task = create(
            &host,
            &project,
            &format!("Task-{n}"),
            Some("main"),
            &goal(line),
        )
        .await;
        let copy = run(&host, &task).await;
        let work = checked(&host, &task).await;
        assert!(copy.exists());
        press(&host, &task, accept_and_merge(&work, n))
            .await
            .unwrap();
        let settled = async || {
            until("the copy was looked at", async || {
                let left = handover(&look(&host, &task).await)
                    .leftover
                    .clone()
                    .unwrap();
                (left != Leftover::Checking).then_some(left)
            })
            .await
        };
        match (settled().await, kept) {
            (Leftover::Removed, None) => assert!(!copy.exists()),
            (Leftover::Kept { folder, reasons }, Some(kept)) => {
                assert_eq!((Path::new(&folder), &reasons[..]), (&*copy, &[kept][..]));
                assert!(copy.exists());
            }
            other => panic!("{n}: {other:?}"),
        }
        if kept == Some(Keep::Ignored) {
            // The user has looked after it.
            fs::remove_dir_all(copy.join("ignored")).unwrap();
            press(&host, &task, WorkAction::ClearCopy).await.unwrap();
            assert_eq!(settled().await, Leftover::Removed);
        }
    }
    assert_eq!(shop.status(), "");
    host.shutdown().await;
}

async fn left_of(host: &PersonalHostBridge, task: &TaskDone) -> Leftover {
    until("the copy was looked at", async || {
        let left = handover(&look(host, task).await).leftover.clone().unwrap();
        (left != Leftover::Checking).then_some(left)
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_moves_no_other_branch_that_the_copy_is_on() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = project(&host, &shop).await;
    let base = shop.tip();
    git(&shop.repo, &["branch", "staging"]);
    for (n, line, branch, kept) in [
        (1, "git switch -q staging; echo a >a.txt", "staging", None),
        (
            2,
            "git switch -qc fix/price; echo b >b.txt",
            "fix/price",
            None,
        ),
        (
            3,
            "git switch -qc fix/keep; echo c >c.txt; mkdir ignored; echo k >ignored/k",
            "fix/keep",
            Some(Keep::Ignored),
        ),
    ] {
        let begun = shop.tip();
        let task = format!("Task-{n}");
        let task = create(&host, &project, &task, Some("main"), &goal(line)).await;
        let copy = run(&host, &task).await;
        let work = checked(&host, &task).await;
        press(&host, &task, accept_and_merge(&work, n))
            .await
            .unwrap();
        match (left_of(&host, &task).await, kept) {
            (Leftover::Removed, None) => assert!(!copy.exists()),
            (Leftover::Kept { reasons, .. }, Some(kept)) => {
                assert_eq!(reasons, [kept]);
                assert_eq!(git(&copy, &["rev-parse", "HEAD"]), begun);
            }
            other => panic!("{n}: {other:?}"),
        }
        assert_eq!(shop.tip(), commit_of(&work));
        assert_eq!(git(&shop.repo, &["rev-parse", branch]), begun, "{branch}");
    }
    assert_eq!(git(&shop.repo, &["rev-parse", "staging"]), base);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_that_was_taken_back_keeps_the_copy() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = project(&host, &shop).await;
    let own = "git -c user.name=a -c user.email=a@a";
    let line = format!(
        "echo a >c.txt; git add c.txt; {own} commit -q -m mine; git reset -q --hard HEAD~1; echo b >d.txt"
    );
    let task = create(&host, &project, "Task", Some("main"), &goal(&line)).await;
    let copy = run(&host, &task).await;
    let work = checked(&host, &task).await;
    press(&host, &task, accept_and_merge(&work, 1))
        .await
        .unwrap();
    let Leftover::Kept { reasons, .. } = left_of(&host, &task).await else {
        panic!("it is lost");
    };
    assert_eq!(reasons, [Keep::TakenBack]);
    // Now a branch has it.
    git(&copy, &["branch", "rescued", "HEAD@{1}"]);
    press(&host, &task, WorkAction::ClearCopy).await.unwrap();
    assert_eq!(left_of(&host, &task).await, Leftover::Removed);
    assert_eq!(git(&shop.repo, &["show", "rescued:c.txt"]), "a");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clean_up_that_broke_off_can_be_done_again() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = project(&host, &shop).await;
    // Of the two commands that prepare the removal the second fails, and then the removal itself.
    let steps = [
        r#"case "$*" in *update-ref\ --no-deref*|*core.sparseCheckout=false\ read-tree\ [0-9a-f]*)
            [ -z "$GIT_INDEX_FILE" ] && { [ -e "$here/one" ] && exit 1; touch "$here/one"; };; esac"#,
        r#"case "$*" in *worktree\ remove*) exit 1;; esac"#,
    ];
    for (n, script) in (1..).zip(steps) {
        let line = goal(&format!("echo a >{n}.txt"));
        let task = create(&host, &project, &format!("Task-{n}"), Some("main"), &line).await;
        let copy = run(&host, &task).await;
        let work = checked(&host, &task).await;
        shop.around("before", script);
        press(&host, &task, accept_and_merge(&work, n))
            .await
            .unwrap();
        let left = left_of(&host, &task).await;
        let folder = copy.to_str().unwrap().to_owned();
        let reasons = vec![];
        assert_eq!(left, Leftover::Kept { folder, reasons }, "{script}");
        shop.calm();
        press(&host, &task, WorkAction::ClearCopy).await.unwrap();
        assert_eq!(left_of(&host, &task).await, Leftover::Removed, "{script}");
    }
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_copy_of_a_second_attempt_goes_too() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = project(&host, &shop).await;
    // It goes on from the first version.
    let line = goal("echo more >>a.txt");
    let task = create(&host, &project, "Task", Some("main"), &line).await;
    run(&host, &task).await;
    let work = checked(&host, &task).await;
    let back = WorkAction::SendBack {
        request: "back".into(),
        candidate: work.verdict.candidate.clone().unwrap().id,
        reason: "More".into(),
        seen: work.seen(),
    };
    press(&host, &task, back).await.unwrap();
    let report = host.manage(&task.id, task.revision, Action::Inspect).await;
    let again = Action::Retry(report.unwrap().unwrap().generation);
    let copy = attempt(&host, &task, again).await;
    let work = checked(&host, &task).await;
    press(&host, &task, accept_and_merge(&work, 1))
        .await
        .unwrap();
    assert_eq!(read(&shop.repo.join("a.txt")), "more\nmore\n");
    assert_eq!(left_of(&host, &task).await, Leftover::Removed);
    assert!(!copy.exists());
    host.shutdown().await;
}
