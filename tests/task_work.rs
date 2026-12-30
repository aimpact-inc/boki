//! From the run of an agent to a version that its project has checked, at the boundary of the Host:
//! the real Device and Worker, real repositories, and stand-ins for `hc`, GitHub and the model.
#![cfg(target_os = "macos")]

mod common;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use boki_app::bridge::{PersonalHostBridge, PersonalHostConfig, RuntimeSource};
use boki_app::managed::{Action, Phase, Report, Work, WorkAction};
use boki_app::tasks::{
    Brief, By, Candidate, Check, CheckGap, Evidence, Fact, Missing, Outcome, Reviews, Rules, Stage,
    TaskAction, TaskChange, TaskCommand, TaskDone, TaskError, TaskQuery, Worth,
};
use byok_kernel::TenantId;
use byok_store::SqliteStore;
use byok_store::runs::{Place, RowChange, RunStore as _, write_rows};
use common::code::{CodeFixture, Launched};
use common::host::{find_boki_worker_binary, find_pi_runtime_binary, open_real_host};
use common::model::Model;
use serde_json::{Value, json};
use tempfile::TempDir;

const KEY: &str = "sk-task-work";
const SECRET: &str = "BOKI_TEST_OWN_SECRET";

struct Shop {
    code: CodeFixture,
    model: Model,
    url: String,
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
}

fn tenant() -> TenantId {
    TenantId::new("tenant-boki").unwrap()
}

/// What a check and Git see: nothing of whoever runs the test.
fn environment(root: &Path) -> BTreeMap<OsString, OsString> {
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
    std::fs::write(path, content).unwrap();
}

fn commit(folder: &Path, message: &str) -> String {
    git(folder, &["add", "."]);
    git(folder, &["commit", "-q", "-m", message]);
    git(folder, &["rev-parse", "HEAD"])
}

fn call(name: &str, arguments: Value) -> Value {
    json!([name, arguments])
}

fn makes(path: &str, content: &str) -> Value {
    call("write", json!({"path": path, "content": content}))
}

fn runs(command: &str) -> Value {
    call("bash", json!({"command": command}))
}

fn doing(calls: &[Value]) -> String {
    format!("[[calls]] {}", json!(calls))
}

async fn until<T>(what: &str, mut look: impl AsyncFnMut() -> Option<T>) -> T {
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

fn alive(pid: &str) -> bool {
    let state = Command::new("/bin/ps")
        .args(["-o", "state=", "-p", pid.trim()])
        .output();
    let state = String::from_utf8(state.unwrap().stdout).unwrap();
    !state.trim().is_empty() && !state.starts_with('Z')
}

impl Shop {
    async fn new() -> Self {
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
        let url = model.serve().await;
        Self {
            code,
            model,
            url,
            _tmp: tmp,
            root,
            repo,
        }
    }

    async fn open(&self) -> Arc<PersonalHostBridge> {
        open(&self.root, &self.code.socket(), &self.code.gh(), &self.url).await
    }

    async fn project(&self, host: &PersonalHostBridge) -> String {
        let folder = self.repo.to_str().unwrap().to_owned();
        let register = TaskAction::Register {
            folder,
            target: None,
        };
        command(host, "register", register).await.unwrap().id
    }

    fn tip(&self) -> String {
        git(&self.repo, &["rev-parse", "main"])
    }

    fn worktrees(&self) -> usize {
        git(&self.repo, &["worktree", "list"]).lines().count()
    }

    /// As the delivery of a version does it.
    fn deliver(&self, version: &Candidate) {
        git(&self.repo, &["merge", "-q", "--ff-only", &version.commit]);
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
    host.save_provider("local", "openai-chat", url, "test", KEY)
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

async fn create(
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
async fn edit(host: &PersonalHostBridge, task: &mut TaskDone, calls: &[Value]) {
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

fn check(name: &str, line: &str) -> Check {
    Check {
        name: name.into(),
        command: line.into(),
        limit_s: 60,
    }
}

async fn set(host: &PersonalHostBridge, project: &str, revision: u64, checks: Vec<Check>) {
    let rules = Rules {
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

async fn inspect(host: &PersonalHostBridge, task: &TaskDone) -> Report {
    let report = host.manage(&task.id, task.revision, Action::Inspect).await;
    report.unwrap().unwrap()
}

/// Begins a run and says yes to all it asks, until it is over.
async fn attempt(host: &PersonalHostBridge, task: &TaskDone, action: Action) -> Report {
    let begun = host.manage(&task.id, task.revision, action).await;
    let begun = begun.unwrap().unwrap();
    assert_eq!(begun.phase, Phase::Preparing, "{begun:?}");
    end(host, task).await
}

async fn end(host: &PersonalHostBridge, task: &TaskDone) -> Report {
    until("the run is over", async || {
        approve(host).await;
        let report = inspect(host, task).await;
        (!report.phase.is_open()).then_some(report)
    })
    .await
}

async fn approve(host: &PersonalHostBridge) -> usize {
    let asks = host.snapshot().await.unwrap().pending_approvals;
    for ask in &asks {
        let (thread, id) = (&ask.thread_id, &ask.approval_id);
        host.decide_thread_approval(thread, id, true, "Approve")
            .await
            .unwrap();
    }
    asks.len()
}

async fn look(host: &PersonalHostBridge, task: &TaskDone) -> Work {
    host.work(&task.id, WorkAction::Look).await.unwrap()
}

/// The version that a run has just made.
async fn version(host: &PersonalHostBridge, task: &TaskDone, action: Action) -> Candidate {
    let report = attempt(host, task, action).await;
    assert_eq!(report.phase, Phase::Ended, "{report:?}");
    look(host, task).await.verdict.candidate.unwrap()
}

async fn check_it(
    host: &PersonalHostBridge,
    task: &TaskDone,
    version: &Candidate,
) -> Result<Work, TaskError> {
    let candidate = version.id.clone();
    host.work(&task.id, WorkAction::RunChecks { candidate })
        .await
}

/// Runs all checks that are missing, to the end.
async fn checked(host: &PersonalHostBridge, task: &TaskDone, version: &Candidate) -> Work {
    check_it(host, task, version).await.unwrap();
    rested(host, task).await
}

async fn rested(host: &PersonalHostBridge, task: &TaskDone) -> Work {
    until("the checks are over", async || {
        let work = look(host, task).await;
        work.checking.is_none().then_some(work)
    })
    .await
}

async fn send_back(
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
fn results(work: &Work) -> BTreeMap<String, (Outcome, Evidence)> {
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

fn prompt(model: &Model) -> String {
    let requests = model.requests();
    let messages = requests.last().unwrap()["messages"]
        .as_array()
        .unwrap()
        .clone();
    let mut asked = messages.iter().filter(|it| it["role"] == "user");
    common::model::text(&asked.next_back().unwrap()["content"])
}

fn refused(result: Result<impl Sized, TaskError>) -> String {
    match result {
        Err(TaskError::Refused(why)) => why.to_owned(),
        Err(error) => panic!("{error:?}"),
        Ok(_) => panic!("it was not refused"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_tasks_go_into_one_local_branch_without_a_push() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let base = shop.tip();
    let first = create(
        &host,
        &project,
        "First",
        Some("main"),
        &[makes("a.txt", "a")],
    )
    .await;
    let a = version(&host, &first, Action::Start).await;
    assert_eq!(
        (
            a.base.as_str(),
            git(&shop.repo, &["rev-parse", &format!("{}^", a.commit)])
        ),
        (base.as_str(), base.clone())
    );
    shop.deliver(&a);

    // GitHub still has the old commit.
    let second = create(
        &host,
        &project,
        "Second",
        Some("main"),
        &[makes("b.txt", "b")],
    )
    .await;
    let b = version(&host, &second, Action::Start).await;
    assert_eq!(b.base, a.commit);
    shop.deliver(&b);
    assert_eq!(git(&shop.repo, &["show", "main:a.txt"]), "a");
    assert_eq!(git(&shop.repo, &["show", "main:b.txt"]), "b");

    // One that goes nowhere begins where GitHub is.
    let nowhere = create(&host, &project, "Nowhere", None, &[makes("c.txt", "c")]).await;
    assert_eq!(version(&host, &nowhere, Action::Start).await.base, base);

    let third = create(
        &host,
        &project,
        "Third",
        Some("main"),
        &[makes("d.txt", "d")],
    )
    .await;
    let begin = async || host.manage(&third.id, third.revision, Action::Start).await;
    let here = shop.tip();
    git(&shop.repo, &["checkout", "-q", "-b", "elsewhere", &base]);
    write(&shop.repo.join("other.txt"), "other");
    let other = commit(&shop.repo, "other");
    for (github, why) in [
        // Nobody has fetched it.
        ("9".repeat(40), "behind"),
        (other, "different ways"),
    ] {
        shop.code.set_sha(&github);
        let refusal = refused(begin().await);
        assert!(refusal.contains(why), "{refusal}");
    }
    shop.code.set_sha(&here);
    git(&shop.repo, &["branch", "-f", "main", &a.commit]);
    assert!(refused(begin().await).contains("behind"));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn work_that_is_sent_back_goes_on_from_its_content() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let base = shop.tip();
    let task = create(
        &host,
        &project,
        "Prices",
        Some("main"),
        &[makes("a.txt", "a")],
    )
    .await;
    let first = version(&host, &task, Action::Start).await;
    let report = inspect(&host, &task).await;
    // Another run would go around the user.
    let retry = Action::Retry(report.generation);
    refused(host.manage(&task.id, task.revision, retry).await);

    let more = doing(&[runs("cat a.txt >seen.txt"), makes("b.txt", "b")]);
    // As much as the user can write. None of it may be cut.
    let reason = format!("Also b. {}\n{more}", "说".repeat(7_800 - more.len()));
    let work = send_back(&host, &task, "back-1", &reason).await;
    assert_eq!(
        (work.verdict.stage, work.verdict.attempt),
        (Stage::Working, 2)
    );
    let second = version(&host, &task, retry).await;
    assert!(prompt(&shop.model).contains(&format!("The user sent it back: {reason}")));
    assert_eq!(second.base, base);
    assert_eq!(
        git(&shop.repo, &["rev-parse", &format!("{}^", second.commit)]),
        base
    );
    let files = git(&shop.repo, &["diff", "--name-only", &base, &second.commit]);
    assert_eq!(files, "a.txt\nb.txt\nseen.txt");
    assert_eq!(
        git(
            &shop.repo,
            &["show", &format!("{}:seen.txt", second.commit)]
        ),
        "a"
    );
    assert!(inspect(&host, &task).await.diff.contains("a.txt"));

    // The branch has moved: the next run begins there, and only hears of the earlier changes.
    write(&shop.repo.join("price.txt"), "2\n");
    let moved = commit(&shop.repo, "by hand");
    let work = look(&host, &task).await;
    assert!(
        work.verdict
            .missing
            .contains(&Missing::TargetMoved { to: moved.clone() })
    );
    let again = doing(&[makes("b.txt", "b again")]);
    send_back(&host, &task, "back-2", &again).await;
    let retry = Action::Retry(inspect(&host, &task).await.generation);
    let third = version(&host, &task, retry).await;
    assert_eq!(third.base, moved);
    let told = prompt(&shop.model);
    assert!(
        told.contains("+++ b/seen.txt") && told.contains(&second.commit),
        "{told}"
    );
    let files = git(&shop.repo, &["diff", "--name-only", &moved, &third.commit]);
    assert_eq!(files, "b.txt");
    assert_ne!(first.commit, second.commit);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_has_the_files_as_they_are_and_names_what_it_leaves_out() {
    let shop = Shop::new().await;
    git(
        &shop.repo,
        &["config", "filter.big.clean", "touch ran-a-filter; cat"],
    );
    // It would forbid the commit.
    let hook = shop.repo.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("/usr/bin/false", &hook).unwrap();
    git(&shop.repo, &["config", "commit.gpgSign", "true"]);
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let base = shop.tip();
    let its_own = "mkdir ignored; echo x >ignored/key; echo 2 >price.txt; echo n >'new file.txt'; \
                   git add price.txt; git update-index --assume-unchanged price.txt; \
                   git -c user.name=a -c user.email=a@a -c commit.gpgSign=false commit -q \
                   --no-verify --allow-empty -m mine; rm .gitignore; echo ignored/ >.gitignore";
    let task = create(&host, &project, "Files", None, &[runs(its_own)]).await;
    let made = version(&host, &task, Action::Start).await;
    let files = git(&shop.repo, &["diff", "--name-only", &base, &made.commit]);
    assert_eq!(files, "new file.txt\nprice.txt");
    let log = git(
        &shop.repo,
        &[
            "log",
            "--format=%an %cn %P %s",
            &format!("{base}..{}", made.commit),
        ],
    );
    assert_eq!(log, format!("Boki Boki {base} Files"));
    assert!(made.limits.contains("ignored/"), "{}", made.limits);
    // Git keeps it, and nobody's branch has it.
    let refs = git(
        &shop.repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            &made.commit,
        ],
    );
    assert_eq!(
        refs,
        format!("refs/boki/candidates/{}/{}", task.id, made.commit)
    );
    assert_eq!(shop.tip(), base);
    let agent =
        |by: &By| matches!(by, By::Agent(agent) if agent.id == "boki" && agent.model.is_none());
    assert!(made.implementers.len() == 1 && agent(&made.implementers[0]));

    // The same again is nothing new.
    let mut task = task;
    edit(&host, &mut task, &[runs("true")]).await;
    send_back(&host, &task, "back", "").await;
    let filter = "echo '*.bin filter=big' >.gitattributes; echo b >a.bin";
    let nested = "git init -q nested; cd nested; git -c user.name=a -c user.email=a@a \
                  -c commit.gpgSign=false commit -q --no-verify --allow-empty -m x";
    for (generation, line, phase, why) in [
        (1, "true", Phase::Failed, "Nothing has changed"),
        (2, filter, Phase::Held, "filter"),
        (3, nested, Phase::Held, "another repository"),
    ] {
        edit(&host, &mut task, &[runs(line)]).await;
        let report = attempt(&host, &task, Action::Retry(generation)).await;
        assert_eq!(report.phase, phase, "{report:?}");
        assert!(report.summary.contains(why), "{report:?}");
        assert!(!Path::new(&report.checkout).join("ran-a-filter").exists());
    }
    let versions = look(&host, &task).await.basis.record.candidates().count();
    assert_eq!(versions, 1);
    // Once the user has put it right in the working copy, looking again is enough.
    let copy = PathBuf::from(inspect(&host, &task).await.checkout);
    std::fs::remove_dir_all(copy.join("nested")).unwrap();
    write(&copy.join("right.txt"), "right");
    let again = Action::Collect(inspect(&host, &task).await.generation);
    host.manage(&task.id, task.revision, again).await.unwrap();
    assert_eq!(end(&host, &task).await.phase, Phase::Ended);
    let made = look(&host, &task).await.verdict.candidate.unwrap();
    assert_eq!(
        git(&shop.repo, &["show", &format!("{}:right.txt", made.commit)]),
        "right"
    );
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_name_that_changes_only_its_case_is_a_change() {
    let shop = Shop::new().await;
    std::fs::create_dir(shop.repo.join("Old")).unwrap();
    for name in ["Foo.txt", "Old/a.txt", "Note.log"] {
        write(&shop.repo.join(name), name);
    }
    write(&shop.repo.join(".gitignore"), "ignored/\n*.log\n");
    git(&shop.repo, &["add", "-f", "Note.log"]);
    commit(&shop.repo, "names");
    shop.code.set_sha(&shop.tip());
    let names = |version: &Candidate| {
        let tree = ["ls-tree", "-r", "--name-only", &version.commit];
        git(&shop.repo, &tree)
    };
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let renames = "git mv Foo.txt foo.txt; mv Old o; mv o old; mv Note.log n; mv n note.log; \
                   echo b >old/b.txt; echo 'uses foo.txt' >price.txt";
    let task = create(&host, &project, "Names", Some("main"), &[runs(renames)]).await;
    let made = version(&host, &task, Action::Start).await;
    let expected = ".gitignore\nfoo.txt\nnote.log\nold/a.txt\nold/b.txt\nprice.txt";
    assert_eq!((&*names(&made), &*made.limits), (expected, ""));

    // The copy of a check has them, and leaves nothing behind.
    let there = "ls | grep -qx foo.txt && ls | grep -qx old && ls | grep -qx note.log";
    set(&host, &project, 0, vec![check("names", there)]).await;
    let before = shop.worktrees();
    let work = checked(&host, &task, &made).await;
    assert_eq!(results(&work)["names"].0, Outcome::Passed);
    assert_eq!(shop.worktrees(), before);

    // So has the next run, which starts from this version.
    let more = doing(&[runs("ls >seen.txt")]);
    send_back(&host, &task, "back", &more).await;
    let retry = Action::Retry(inspect(&host, &task).await.generation);
    let next = version(&host, &task, retry).await;
    assert_eq!(names(&next), format!("{expected}\nseen.txt"));
    let seen = git(&shop.repo, &["show", &format!("{}:seen.txt", next.commit)]);
    assert_eq!(seen, "foo.txt\nnote.log\nold\nprice.txt\nseen.txt");

    let alone = [runs("git mv Foo.txt foo.txt")];
    let task = create(&host, &project, "Alone", None, &alone).await;
    let made = version(&host, &task, Action::Start).await;
    assert!(names(&made).contains("foo.txt"));

    // Files of two folders that are one on this disk: nobody has renamed them.
    let id = git(&shop.repo, &["rev-parse", "HEAD:price.txt"]);
    let also = |names: &[&str]| {
        for name in names {
            let entry = format!("100644,{id},{name}");
            let add = ["update-index", "--add", "--cacheinfo", &entry];
            git(&shop.repo, &add);
        }
        git(&shop.repo, &["commit", "-q", "-m", "more"]);
        shop.code.set_sha(&shop.tip());
    };
    also(&["old/in/c.txt", "Old/In/d.txt"]);
    let task = create(&host, &project, "Both", None, &[makes("a.txt", "a")]).await;
    let made = version(&host, &task, Action::Start).await;
    let changed = ["diff", "--name-status", &made.base, &made.commit];
    assert_eq!(git(&shop.repo, &changed), "A\ta.txt");

    // Of two such files this disk has only one. Neither may be lost without a word.
    also(&["Price.txt"]);
    let task = create(&host, &project, "Two", None, &[makes("a.txt", "a")]).await;
    let report = attempt(&host, &task, Action::Start).await;
    assert_eq!(report.phase, Phase::Held, "{report:?}");
    assert!(report.summary.contains("every file"), "{report:?}");
    host.shutdown().await;
}

/// What a run hands to a service of the system isn't ended with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_process_that_is_left_in_the_copy_holds_up_only_the_version() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = create(&host, &project, "Server", None, &[makes("a.txt", "a")]).await;
    let begun = host.manage(&task.id, task.revision, Action::Start).await;
    let copy = begun.unwrap().unwrap().checkout;
    until("it asks", async || {
        let asks = host.snapshot().await.unwrap().pending_approvals;
        (!asks.is_empty()).then_some(())
    })
    .await;
    let mut server = Command::new("/bin/sleep");
    let mut server = server.arg("600").current_dir(copy).spawn().unwrap();
    let held = end(&host, &task).await;
    assert_eq!(held.phase, Phase::Held, "{held:?}");
    let process = format!("process {}.", server.id());
    assert!(held.summary.ends_with(&process), "{held:?}");
    assert_eq!(host.active_code_task().await.unwrap(), None);
    let other = create(&host, &project, "Other", None, &[makes("b.txt", "b")]).await;
    version(&host, &other, Action::Start).await;

    server.kill().unwrap();
    server.wait().unwrap();
    let collect = Action::Collect(held.generation);
    host.manage(&task.id, task.revision, collect).await.unwrap();
    assert_eq!(end(&host, &task).await.phase, Phase::Ended);
    let made = look(&host, &task).await.verdict.candidate.unwrap();
    assert_eq!(
        git(&shop.repo, &["show", &format!("{}:a.txt", made.commit)]),
        "a"
    );
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_was_made_for_another_goal_is_no_answer_to_the_new_one() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let line = "git init -q nested; echo a >a.txt; cd nested; git -c user.name=a \
                -c user.email=a@a -c commit.gpgSign=false commit -q --no-verify --allow-empty -m x";
    let mut task = create(&host, &project, "Goal", Some("main"), &[runs(line)]).await;
    let held = attempt(&host, &task, Action::Start).await;
    assert_eq!(held.phase, Phase::Held, "{held:?}");
    std::fs::remove_dir_all(Path::new(&held.checkout).join("nested")).unwrap();
    edit(&host, &mut task, &[makes("b.txt", "b")]).await;
    let collect = Action::Collect(held.generation);
    host.manage(&task.id, task.revision, collect).await.unwrap();
    let report = end(&host, &task).await;
    assert_eq!(report.phase, Phase::Failed, "{report:?}");
    assert!(report.summary.contains("was edited"), "{report:?}");
    assert_eq!(
        look(&host, &task).await.basis.record.candidates().count(),
        0
    );

    // The work isn't lost: the run for the new goal goes on from it.
    let made = version(&host, &task, Action::Retry(report.generation)).await;
    let files = git(
        &shop.repo,
        &["diff", "--name-only", &made.base, &made.commit],
    );
    assert_eq!(files, "a.txt\nb.txt");
    assert_eq!(made.implementers.len(), 2);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checks_run_on_the_version_alone_and_only_their_exit_code_counts() {
    let shop = Shop::new().await;
    // Neither Boki nor a check takes the program of a repository for the one of the user.
    program(
        &shop.repo.join("git"),
        &format!("touch {}/ran", shop.root.display()),
    );
    std::fs::create_dir(shop.root.join("strange")).unwrap();
    program(
        &shop.root.join("strange/git"),
        &format!("touch {}/ran", shop.root.display()),
    );
    commit(&shop.repo, "a program");
    shop.code.set_sha(&shop.tip());
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let calls = [
        runs("mkdir ignored; echo x >ignored/key"),
        makes("a.txt", "a"),
    ];
    let task = create(&host, &project, "Checked", Some("main"), &calls).await;
    let a = version(&host, &task, Action::Start).await;

    // Nobody has said what this project asks for.
    assert_eq!(
        look(&host, &task).await.verdict.missing,
        [Missing::NoPolicy]
    );
    refused(check_it(&host, &task, &a).await);

    let good =
        format!("test -e a.txt && test ! -e ignored && test -z \"${SECRET}\" && git --version");
    let rules = vec![
        check("good", &good),
        check("bad", "echo passed; exit 3"),
        check("lines", "false\ntrue"),
    ];
    set(&host, &project, 0, rules.clone()).await;
    let before = shop.worktrees();
    let work = checked(&host, &task, &a).await;
    let found = results(&work);
    assert_eq!(
        (found["good"].0, found["bad"].0),
        (Outcome::Passed, Outcome::Failed)
    );
    // Not only that of the last line.
    assert_eq!(found["lines"].0, Outcome::Failed);
    let missing = &work.verdict.missing;
    assert!(
        matches!(&missing[..], [Missing::Check { check, why: CheckGap::Failed { .. } }, ..] if check == "bad"),
        "{missing:?}"
    );
    assert_eq!(work.verdict.stage, Stage::Verifying);
    assert!(!shop.root.join("ran").exists());
    assert_eq!(shop.worktrees(), before);
    // What it printed is in a file for this user alone, and the record only says where.
    let output = Path::new(&found["bad"].1.artifact);
    assert!(output.starts_with(shop.root.join("state")));
    assert_eq!(std::fs::read_to_string(output).unwrap(), "passed\n");
    assert_eq!(
        output.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    let bad = work.basis.record.evidence();
    let bad = bad.filter(|(_, it)| it.covers.contains("exit 3")).last();
    let shown = host.check_output(&task.id, bad.unwrap().0).await.unwrap();
    assert_eq!(shown, "passed");
    refused(host.check_output(&task.id, "../state/host/byok").await);
    let kept = serde_json::to_string(&work.basis.record.entries).unwrap();
    assert!(!kept.contains("passed\\n"));

    // The next version has none of them.
    let again = doing(&[makes("b.txt", "b")]);
    let work = send_back(&host, &task, "back", &again).await;
    assert!(work.verdict.candidate.is_none());
    let retry = Action::Retry(inspect(&host, &task).await.generation);
    let b = version(&host, &task, retry).await;
    let told = prompt(&shop.model);
    assert!(
        told.contains("- bad: echo passed; exit 3") && !told.contains("- good"),
        "{told}"
    );
    let missing = look(&host, &task).await.verdict.missing;
    let not_run = |name: &str| Missing::Check {
        check: name.into(),
        why: CheckGap::NotRun,
    };
    assert!(missing.contains(&not_run("good")) && missing.contains(&not_run("bad")));
    assert!(matches!(
        check_it(&host, &task, &a).await,
        Err(TaskError::Stale)
    ));

    // A pass is one of the command that the project has now.
    checked(&host, &task, &b).await;
    let rules = vec![check("good", "true"), rules[1].clone()];
    set(&host, &project, 1, rules).await;
    let missing = look(&host, &task).await.verdict.missing;
    let other = missing.iter().any(|it| {
        matches!(it, Missing::Check { check, why: CheckGap::NotCounted { worth: Worth::OtherDefinition, .. } } if check == "good")
    });
    assert!(other, "{missing:?}");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_that_is_set_up_in_git_changes_what_a_check_sees() {
    let shop = Shop::new().await;
    let (bin, ran) = (shop.root.join("bin"), shop.root.join("ran"));
    let environment = shop.root.join("environment");
    std::fs::create_dir(&bin).unwrap();
    // Runs a hook of the settings, as Git does since 2.54.
    let newer = format!(
        "env >>{}\n/usr/bin/git \"$@\"; code=$?\n\
         case \"$*\" in *' worktree add '*|*' reset '*|*' update-ref '*)\n\
         [ \"$(/usr/bin/git config --type=bool --default=true hook.h.enabled)\" = false ] ||\n\
         sh -c \"$(/usr/bin/git config hook.h.command)\";; esac\nexit $code",
        environment.display()
    );
    program(&bin.join("git"), &newer);
    let hook = format!("echo hook >>{}", ran.display());
    git(&shop.repo, &["config", "hook.h.event", "post-checkout"]);
    git(&shop.repo, &["config", "hook.h.command", &hook]);
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = create(
        &host,
        &project,
        "Setup",
        Some("main"),
        &[makes("a.txt", "a")],
    )
    .await;
    let made = version(&host, &task, Action::Start).await;

    // The first check sets up a filter for its own copy, and one for all that come after it.
    let own = format!(
        "git config filter.own.clean 'touch {}; cat'; echo '* filter=own' >.gitattributes; \
         touch price.txt",
        ran.display()
    );
    let next = format!(
        "all=$(git rev-parse --path-format=absolute --git-common-dir); \
         git config --file {0}/next filter.next.smudge 'sed s/1/9/'; \
         git config --file {0}/next filter.next.clean 'sed s/9/1/'; \
         git config --file $all/config 'includeIf.gitdir:**/worktrees/check-*.path' {0}/next; \
         mkdir -p $all/info; echo 'price.txt filter=next' >>$all/info/attributes",
        shop.root.display()
    );
    let nine = check("nine", "grep -q 9 price.txt");
    let rules = vec![check("own", &own), check("next", &next), nine.clone()];
    set(&host, &project, 0, rules).await;
    let found = results(&checked(&host, &task, &made).await);
    assert_eq!(found["own"].0, Outcome::Passed);
    assert_eq!(found["next"].0, Outcome::Passed);
    assert_eq!(found["nine"].0, Outcome::Failed);
    assert!(!ran.exists());
    let environment = std::fs::read_to_string(environment).unwrap();
    assert!(!environment.contains(SECRET));

    // Whatever else changes the files of the copy: then the check says nothing about the version.
    let changes = "/usr/bin/git \"$@\"; code=$?\n\
                   case \"$*\" in *' reset '*) echo 9 >price.txt;; esac\nexit $code";
    program(&bin.join("git"), changes);
    set(
        &host,
        &project,
        1,
        vec![Check {
            limit_s: 50,
            ..nine
        }],
    )
    .await;
    let nine = results(&checked(&host, &task, &made).await)["nine"].clone();
    assert_eq!(nine.0, Outcome::Unfinished, "{nine:?}");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_that_does_not_end_by_itself_never_passes() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = create(
        &host,
        &project,
        "Checked",
        Some("main"),
        &[makes("a.txt", "a")],
    )
    .await;
    let a = version(&host, &task, Action::Start).await;
    let pids = |name: &str| std::fs::read_to_string(shop.root.join(name)).unwrap_or_default();
    let stays = |name: &str| {
        format!(
            "(trap '' TERM; exec sleep 300) & echo $! >{}/{name}",
            shop.root.display()
        )
    };
    let builds =
        "mkdir target; echo '*' >target/.gitignore; echo built >target/out; echo new >new.txt";
    let slow = Check {
        limit_s: 1,
        ..check("slow", &format!("{}; wait", stays("slow")))
    };
    let rules = vec![
        check(
            "changes",
            &format!("{builds}; echo 9 >price.txt; {}", stays("left")),
        ),
        slow,
        check("killed", "kill -9 $$"),
    ];
    set(&host, &project, 0, rules).await;
    let before = shop.worktrees();
    let work = checked(&host, &task, &a).await;
    let found = results(&work);
    let result = |name: &str| (found[name].0, found[name].1.limits.as_str());
    let (outcome, limits) = result("changes");
    assert_eq!(outcome, Outcome::Passed);
    assert!(
        limits.contains("changed files") && limits.contains("left processes"),
        "{limits}"
    );
    let (outcome, limits) = result("slow");
    assert!(
        outcome == Outcome::Unfinished && limits.contains("time limit"),
        "{limits}"
    );
    assert_eq!(result("killed").0, Outcome::Unfinished);
    assert!(!alive(&pids("left")) && !alive(&pids("slow")));
    assert_eq!(shop.worktrees(), before);
    assert_eq!(
        git(&shop.repo, &["show", &format!("{}:price.txt", a.commit)]),
        "1"
    );

    // The user stops it, or leaves Boki.
    set(
        &host,
        &project,
        1,
        vec![check("long", &format!("{}; wait", stays("long")))],
    )
    .await;
    let begun = check_it(&host, &task, &a).await.unwrap();
    assert_eq!(begun.checking.unwrap().check, "long");
    until("it runs", async || (!pids("long").is_empty()).then_some(())).await;
    refused(check_it(&host, &task, &a).await);
    host.work(&task.id, WorkAction::StopChecks).await.unwrap();
    let work = rested(&host, &task).await;
    assert_eq!(results(&work)["long"].0, Outcome::Unfinished);
    assert!(!alive(&pids("long")));

    std::fs::remove_file(shop.root.join("long")).unwrap();
    check_it(&host, &task, &a).await.unwrap();
    until("it runs", async || (!pids("long").is_empty()).then_some(())).await;
    host.shutdown().await;
    assert!(!alive(&pids("long")));
    drop(host);
    let host = shop.open().await;
    let work = look(&host, &task).await;
    let long = work
        .basis
        .record
        .evidence()
        .filter(|(_, it)| it.covers.contains("/long"));
    assert_eq!(long.count(), 2);
    assert_eq!(results(&work)["long"].0, Outcome::Unfinished);
    assert_eq!(shop.worktrees(), before);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_tasks_go_on_while_a_check_runs() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = create(
        &host,
        &project,
        "Checked",
        Some("main"),
        &[makes("a.txt", "a")],
    )
    .await;
    let a = version(&host, &task, Action::Start).await;
    let go = shop.root.join("go");
    let wait = format!("until [ -e {} ]; do sleep 0.05; done", go.display());
    set(
        &host,
        &project,
        0,
        vec![check("slow", &wait), check("next", "true")],
    )
    .await;
    check_it(&host, &task, &a).await.unwrap();

    // Another run with its approvals, and an edit.
    let mut other = create(
        &host,
        &project,
        "Other",
        Some("main"),
        &[makes("b.txt", "b")],
    )
    .await;
    version(&host, &other, Action::Start).await;
    edit(&host, &mut other, &[]).await;
    assert_eq!(look(&host, &task).await.checking.unwrap().check, "slow");

    // Without GitHub nothing new begins, and what ran is not lost.
    shop.code.state("offline");
    write(&go, "");
    // Nobody but the loop asks now, and it does so once "slow" is on record. After this answer it ends.
    until("the loop misses GitHub", async || {
        shop.code.was_missed().then_some(())
    })
    .await;
    let lost = until("GitHub is missed", async || {
        host.work(
            &task.id,
            WorkAction::RunChecks {
                candidate: a.id.clone(),
            },
        )
        .await
        .err()
    })
    .await;
    assert!(!matches!(lost, TaskError::Stale), "{lost:?}");
    shop.code.state("ok");
    let work = until("GitHub is back", async || {
        host.tasks(TaskQuery {
            limit: 1,
            ..TaskQuery::default()
        })
        .await
        .ok()?;
        let work = host.work(&task.id, WorkAction::Look).await.ok()?;
        work.checking.is_none().then_some(work)
    })
    .await;
    let found = results(&work);
    assert_eq!(
        (found["slow"].0, found.contains_key("next")),
        (Outcome::Passed, false)
    );
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_what_the_user_saw_is_changed_and_a_delivery_notices_it() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let rules = |checks| TaskAction::Rules {
        project: project.clone(),
        revision: 0,
        rules: Rules {
            checks,
            ..Rules::default()
        },
    };
    for wrong in [
        vec![check("", "true")],
        vec![check("a", " ")],
        vec![check("a", "true"), check("A", "false")],
        vec![Check {
            limit_s: 0,
            ..check("a", "true")
        }],
    ] {
        refused(command(&host, "wrong", rules(wrong)).await);
    }
    let first = command(&host, "one", rules(vec![check("a", "true")]))
        .await
        .unwrap();
    let again = command(&host, "one", rules(vec![check("a", "true")]))
        .await
        .unwrap();
    assert_eq!(first, again);
    let late = command(&host, "two", rules(vec![])).await;
    assert!(matches!(late, Err(TaskError::Stale)), "{late:?}");

    let task = create(
        &host,
        &project,
        "Checked",
        Some("main"),
        &[makes("a.txt", "a")],
    )
    .await;
    version(&host, &task, Action::Start).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    let commit = async |basis: &boki_app::tasks::Basis| {
        write_rows(&store, &tenant(), basis.checks().unwrap(), vec![]).await
    };
    let seen = look(&host, &task).await.basis;
    commit(&seen).await.unwrap();
    set(&host, &project, 1, vec![]).await;
    assert!(commit(&seen).await.is_err());
    commit(&look(&host, &task).await.basis).await.unwrap();
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_that_waits_is_made_of_the_files_as_they_are_then() {
    let shop = Shop::new().await;
    // Git waits after the commit, so that GitHub can go away before the version is up.
    let path = |name: &str| shop.root.join(name);
    let (here, go) = (path("here"), path("go"));
    std::fs::create_dir(path("bin")).unwrap();
    let waits = format!(
        "case \"$*\" in *--stat*) touch {}; until [ -e {} ]; do sleep 0.05; done;; esac\n\
         exec /usr/bin/git \"$@\"",
        here.display(),
        go.display()
    );
    program(&path("bin/git"), &waits);
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let calls = [makes("a.txt", "a")];
    let task = create(&host, &project, "Waits", Some("main"), &calls).await;
    host.manage(&task.id, task.revision, Action::Start)
        .await
        .unwrap();
    let ask = async |action| host.manage(&task.id, task.revision, action).await.ok()?;
    until("the commit is made", async || {
        approve(&host).await;
        ask(Action::Inspect).await;
        here.exists().then_some(())
    })
    .await;
    // It has given the place of the device back, also in the eyes of a window without GitHub.
    assert_eq!(inspect(&host, &task).await.phase, Phase::Collecting);
    assert_eq!(host.active_code_task().await.unwrap(), None);
    shop.code.state("offline");
    write(&go, "");
    let held = until("it waits", async || {
        ask(Action::Inspect).await.filter(|it| !it.phase.is_open())
    })
    .await;
    assert_eq!(held.phase, Phase::Held, "{held:?}");

    write(&Path::new(&held.checkout).join("a.txt"), "corrected");
    shop.code.state("ok");
    until("GitHub is back", async || {
        host.tasks(TaskQuery::default()).await.ok()
    })
    .await;
    ask(Action::Collect(held.generation)).await.unwrap();
    let report = end(&host, &task).await;
    assert_eq!(report.phase, Phase::Ended, "{report:?}");
    let made = look(&host, &task).await.verdict.candidate.unwrap();
    let file = format!("{}:a.txt", made.commit);
    assert_eq!(git(&shop.repo, &["show", &file]), "corrected");
    assert!(report.diff.contains("+corrected"), "{}", report.diff);
    host.shutdown().await;
}

/// Writes a row as another version of Boki would.
async fn put(store: &SqliteStore, area: &str, key: &str, body: &Value, places: &[(&str, &str)]) {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_of_another_version_of_boki_holds_up_only_its_own_task() {
    let shop = Shop::new().await;
    let mut host = shop.open().await;
    let project = shop.project(&host).await;
    let calls = [makes("a.txt", "a")];
    let task = create(&host, &project, "One", None, &calls).await;
    let other = create(&host, &project, "Two", None, &calls).await;
    version(&host, &task, Action::Start).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    let area = "boki.code_run";
    let row = async || store.load_row(&tenant(), area, &task.id).await.unwrap();
    let mut old: Value = serde_json::from_str(&row().await.unwrap().value).unwrap();
    old["report"]["phase"] = json!("Running");
    let mut newer = old.clone();
    newer["format"] = json!(3);
    // As the first ones were.
    old["format"] = json!(1);
    old["report"]["check"] = json!("");
    for field in ["attempt", "brief", "told", "replaces", "given", "made"] {
        old.as_object_mut().unwrap().remove(field);
    }
    let mut action = Action::Start;
    for body in [old, newer] {
        put(
            &store,
            area,
            &task.id,
            &body,
            &[("runs", ""), ("active", "")],
        )
        .await;
        host.shutdown().await;
        drop(host);
        host = shop.open().await;
        let query = TaskQuery {
            limit: 10,
            ..TaskQuery::default()
        };
        let board = host.tasks(query).await.unwrap();
        assert_eq!(board.tasks.len(), 2);
        assert_eq!(board.other_runs, [task.id.as_str()]);
        assert_eq!(host.active_code_task().await.unwrap(), None);
        let report = attempt(&host, &other, action).await;
        assert_eq!(report.phase, Phase::Ended, "{report:?}");
        action = Action::Retry(report.generation);
        // What it did last isn't known, so nothing is done with it.
        let edit = TaskChange::Edit(Brief {
            title: "Over it".into(),
            ..Brief::default()
        });
        let edit = TaskAction::Change {
            task: task.id.clone(),
            revision: task.revision,
            change: edit,
        };
        let refused = command(&host, "edit", edit).await;
        assert!(matches!(refused, Err(TaskError::OtherBoki)), "{refused:?}");
        for action in [Action::Inspect, Action::Start, Action::Retry(1)] {
            let refused = host.manage(&task.id, task.revision, action).await;
            assert!(matches!(refused, Err(TaskError::OtherBoki)), "{refused:?}");
        }
        assert_eq!(row().await.unwrap().value, body.to_string());
        send_back(
            &host,
            &other,
            &format!("back-{action:?}"),
            &doing(&[makes("b.txt", "b")]),
        )
        .await;
    }
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_without_an_answer_is_found_again_and_never_repeated() {
    let shop = Shop::new().await;
    shop.code.launch(Launched::Lost);
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let calls = [makes("a.txt", "a")];
    let task = create(&host, &project, "Lost", None, &calls).await;
    let begun = host.manage(&task.id, task.revision, Action::Start).await;
    let generation = begun.unwrap().unwrap().generation;
    let place = Some((task.id.clone(), task.revision, generation));
    let report = until("the run is over", async || {
        let held = host.active_code_task().await.unwrap();
        let report = inspect(&host, &task).await;
        assert!(held == place || !report.phase.is_active(), "{report:?}");
        approve(&host).await;
        (!report.phase.is_open()).then_some(report)
    })
    .await;
    // Its Worker ran without Boki, so what it left is no result. The place is free again.
    assert_eq!(report.phase, Phase::Failed, "{report:?}");
    assert!(report.terminal.is_some(), "{report:?}");
    assert_eq!(shop.code.launches(), 1);
    assert_eq!(host.active_code_task().await.unwrap(), None);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_result_that_is_not_kept_is_named_and_holds_nobody_up() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let calls = [makes("a.txt", "a")];
    let task = create(&host, &project, "One", None, &calls).await;
    let made = version(&host, &task, Action::Start).await;
    // As long as the rules allow, and it counts.
    let long = "检".repeat(200);
    let ran = shop.root.join("ran");
    let line = format!("echo x >>{}", ran.display());
    set(&host, &project, 0, vec![check(&long, &line)]).await;
    let work = checked(&host, &task, &made).await;
    assert_eq!(results(&work)[&long].0, Outcome::Passed);
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "x\n");
    let more = Rules {
        checks: vec![check(&format!("{long}检"), "true")],
        ..Rules::default()
    };
    let more = TaskAction::Rules {
        project: project.clone(),
        revision: 1,
        rules: more,
    };
    refused(command(&host, "longer", more).await);

    // A newer Boki adds to the record while a check runs.
    let go = shop.root.join("go");
    let wait = format!("until [ -e {} ]; do sleep 0.05; done", go.display());
    set(&host, &project, 1, vec![check("wait", &wait)]).await;
    check_it(&host, &task, &made).await.unwrap();
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    let key = format!("{}/99", task.id);
    let area = "boki.task_evidence";
    put(
        &store,
        area,
        &key,
        &json!({"format": 2}),
        &[("task", &task.id)],
    )
    .await;
    write(&go, "");
    let work = rested(&host, &task).await;
    assert!(!results(&work).contains_key("wait"));
    assert!(work.unkept.unwrap().contains("a newer Boki"));

    // Neither that check nor one that only a newer Boki can read keeps another from its own.
    let newer = json!({"format": 9});
    put(&store, "boki.check_run", "check-9", &newer, &[("open", "")]).await;
    let other = create(&host, &project, "Two", None, &calls).await;
    let made = version(&host, &other, Action::Start).await;
    let work = checked(&host, &other, &made).await;
    assert_eq!(results(&work)["wait"].0, Outcome::Passed);
    assert_eq!(work.unkept, None);
    let row = store.load_row(&tenant(), "boki.check_run", "check-9").await;
    assert_eq!(row.unwrap().unwrap().value, newer.to_string());
    host.shutdown().await;
}

// --- Crashes ---

fn program(path: &Path, lines: &str) {
    write(path, &format!("#!/bin/sh\n{lines}\n"));
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Also when a test fails.
struct Killed(std::process::Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The other process of the tests below. It is killed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a part of other tests"]
async fn a_host_to_be_killed() {
    let Ok(given) = std::env::var("BOKI_TEST_HOST") else {
        return;
    };
    let given: Vec<String> = serde_json::from_str(&given).unwrap();
    let path = |at: usize| Path::new(&given[at]);
    let host = open(path(0), path(1), path(2), &given[3]).await;
    let revision = given[5].parse().unwrap();
    let task = TaskDone {
        id: given[4].clone(),
        revision,
        created: false,
    };
    match given.get(6) {
        Some(candidate) => {
            let candidate = candidate.clone();
            host.work(&task.id, WorkAction::RunChecks { candidate })
                .await
                .unwrap();
        }
        None => {
            _ = host
                .manage(&task.id, task.revision, Action::Start)
                .await
                .unwrap()
        }
    }
    loop {
        approve(&host).await;
        let _ = host.manage(&task.id, task.revision, Action::Inspect).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Shop {
    /// Runs another Host for `task` until the file is there, and kills it.
    async fn crash(&self, task: &TaskDone, candidate: Option<&Candidate>, file: &Path) {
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
            file.exists().then_some(())
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_while_the_version_is_made_leaves_one_version() {
    // Before the commit, before its ref, and before Boki has noted it.
    for step in ["commit-tree", "update-ref", "--stat"] {
        let shop = Shop::new().await;
        let host = shop.open().await;
        let project = shop.project(&host).await;
        let task = create(
            &host,
            &project,
            "Crash",
            Some("main"),
            &[makes("a.txt", "a")],
        )
        .await;
        host.shutdown().await;
        drop(host);
        let (bin, here) = (shop.root.join("bin"), shop.root.join("here"));
        std::fs::create_dir(&bin).unwrap();
        let stops = format!(
            "case \"$*\" in *\"{step}\"*) touch {}; while kill -0 $PPID; do sleep 0.02; done; exit 1;; esac\nexec /usr/bin/git \"$@\"",
            here.display()
        );
        program(&bin.join("git"), &stops);
        shop.crash(&task, None, &here).await;
        std::fs::remove_file(bin.join("git")).unwrap();

        let host = shop.open().await;
        let report = end(&host, &task).await;
        assert_eq!(report.phase, Phase::Ended, "{step}: {report:?}");
        let work = look(&host, &task).await;
        let made: Vec<_> = work.basis.record.candidates().collect();
        assert_eq!(made.len(), 1, "{step}");
        let refs = git(
            &shop.repo,
            &["for-each-ref", "--format=%(objectname)", "refs/boki"],
        );
        assert_eq!(refs, made[0].commit, "{step}");
        assert_eq!(git(&shop.repo, &["show", &format!("{refs}:a.txt")]), "a");
        host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_while_a_check_runs_proves_nothing() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = create(
        &host,
        &project,
        "Crash",
        Some("main"),
        &[makes("a.txt", "a")],
    )
    .await;
    let a = version(&host, &task, Action::Start).await;
    let pid = shop.root.join("pid");
    let long = format!(
        "echo $$ >{0}.new; mv {0}.new {0}; exec sleep 300",
        pid.display()
    );
    set(&host, &project, 0, vec![check("long", &long)]).await;
    host.shutdown().await;
    drop(host);
    let before = shop.worktrees();
    shop.crash(&task, Some(&a), &pid).await;
    let running = std::fs::read_to_string(&pid).unwrap();
    assert!(shop.worktrees() > before);

    let host = shop.open().await;
    let work = until("the check is settled", async || {
        let work = look(&host, &task).await;
        (!results(&work).is_empty()).then_some(work)
    })
    .await;
    assert!(!alive(&running));
    assert_eq!(results(&work)["long"].0, Outcome::Unfinished);
    assert_eq!(shop.worktrees(), before);
    // The place is free again.
    set(&host, &project, 1, vec![check("long", "true")]).await;
    let work = until("the next one can run", async || {
        check_it(&host, &task, &a).await.ok()
    })
    .await;
    assert_eq!(work.verdict.stage, Stage::Verifying);
    let work = rested(&host, &task).await;
    assert_eq!(results(&work)["long"].0, Outcome::Passed);
    assert_eq!(work.verdict.stage, Stage::InReview);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovery_keeps_a_different_worktree_at_the_old_check_path() {
    replaced_check_copy(false).await;
    replaced_check_copy(true).await;
}

async fn replaced_check_copy(dirty: bool) {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = create(
        &host,
        &project,
        "Replaced-check",
        Some("main"),
        &[makes("a.txt", "a")],
    )
    .await;
    let candidate = version(&host, &task, Action::Start).await;
    let marker = shop.root.join("ready");
    let command = format!(
        "pwd -P >{0}.new; mv {0}.new {0}; exec sleep 300",
        marker.display()
    );
    set(&host, &project, 0, vec![check("long", &command)]).await;
    host.shutdown().await;
    drop(host);
    shop.crash(&task, Some(&candidate), &marker).await;
    let recorded = std::fs::read_to_string(marker).unwrap();
    let copy = Path::new(recorded.trim());
    git(
        &shop.repo,
        &[
            "worktree",
            "move",
            copy.to_str().unwrap(),
            shop.root.join("original").to_str().unwrap(),
        ],
    );
    git(
        &shop.repo,
        &[
            "worktree",
            "add",
            "--detach",
            copy.to_str().unwrap(),
            &candidate.commit,
        ],
    );
    if dirty {
        write(&copy.join("personal.txt"), "untracked");
        write(&copy.join("price.txt"), "edited");
    }
    let host = shop.open().await;
    let evidence = until("recovery", async || {
        results(&look(&host, &task).await).remove("long")
    })
    .await;
    assert_eq!(evidence.0, Outcome::Unfinished);
    assert!(evidence.1.limits.contains("could not be removed"));
    assert!(
        copy.join(".git").is_file(),
        "the replacement is still a worktree"
    );
    if dirty {
        assert_eq!(
            std::fs::read_to_string(copy.join("personal.txt")).unwrap(),
            "untracked"
        );
        assert_eq!(
            std::fs::read_to_string(copy.join("price.txt")).unwrap(),
            "edited"
        );
    }
    host.shutdown().await;
}
