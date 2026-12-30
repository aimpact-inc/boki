//! Bringing an accepted commit into a local branch, with real Git in temporary repositories. A
//! script stands in front of `git`, notes each command and can break one off at its real place.
#![cfg(target_os = "macos")]

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use boki_app::delivery::{
    Aim, Blocked, BranchNow, Change, Checkout, Close, Deliveries, Delivery, DeliveryError,
    FolderNow, Keep, Kind, Order, Outcome, Place, Preview, Repository, Unclear, Verdict,
};
use byok_kernel::TenantId;
use byok_store::SqliteStore;
use byok_store::runs::{RowChange, RowCheck, RunStore as _, write_rows};
use serde_json::json;
use tempfile::TempDir;

const MAIN: &str = "refs/heads/main";
const NOW: u64 = 1_000;
/// In front of `git`. `before` and `after` are pieces of shell that a test writes.
const SHIM: &str = r#"#!/bin/sh
here=${0%/bin/git}
printf '%s\n' "$*" >> "$here/log"
[ -f "$here/before" ] && . "$here/before"
/usr/bin/git "$@"
code=$?
[ -f "$here/after" ] && . "$here/after"
exit $code
"#;

/// A repository with `main` checked out in its main folder, and a candidate in the worktree of a
/// task.
struct Stage {
    _tmp: Option<TempDir>,
    root: PathBuf,
    project: PathBuf,
    /// Not in ASCII, as folders often are.
    task: PathBuf,
}

impl Stage {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let mut stage = Self::at(tmp.path().canonicalize().unwrap());
        stage._tmp = Some(tmp);
        for folder in ["home", "bin", "project"] {
            fs::create_dir(stage.root.join(folder)).unwrap();
        }
        let shim = stage.root.join("bin/git");
        fs::write(&shim, SHIM).unwrap();
        executable(&shim);
        let user = "[user]\nname = t\nemail = t@t\n";
        fs::write(stage.root.join("home/gitconfig"), user).unwrap();
        stage.git(&stage.project, &["init", "-q", "-b", "main"]);
        for (name, text) in [
            ("a.txt", "one\n"),
            ("Case.txt", "case\n"),
            ("old/x.txt", "x\n"),
            ("other.txt", "other\n"),
        ] {
            write(stage.project.join(name), text);
        }
        stage.commit(&stage.project, "base");
        let task = stage.task.to_str().unwrap();
        stage.git(&stage.project, &["worktree", "add", "-qb", "task", task]);
        stage
    }

    fn at(root: PathBuf) -> Self {
        Self {
            _tmp: None,
            project: root.join("project"),
            task: root.join("工作 副本"),
            root,
        }
    }

    /// With a candidate that changes one file and adds another.
    fn with_candidate() -> Self {
        let stage = Self::new();
        write(stage.task.join("a.txt"), "two\n");
        write(stage.task.join("new.txt"), "new\n");
        stage.commit(&stage.task, "candidate");
        stage
    }

    /// The environment of Boki. It has a `GIT_DIR` around it, as inside of a hook of another
    /// repository.
    fn environment(&self) -> Vec<(OsString, OsString)> {
        self.environment_with(&format!(
            "{}:/usr/bin:/bin",
            self.root.join("bin").display()
        ))
    }

    fn environment_with(&self, path: &str) -> Vec<(OsString, OsString)> {
        let home = self.root.join("home");
        [
            ("PATH", path.to_owned()),
            ("HOME", home.display().to_string()),
            ("XDG_CONFIG_HOME", home.display().to_string()),
            ("GIT_CONFIG_SYSTEM", "/dev/null".into()),
            (
                "GIT_CONFIG_GLOBAL",
                home.join("gitconfig").display().to_string(),
            ),
            ("GIT_DIR", "/nowhere".into()),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .into()
    }

    fn try_git(&self, folder: &Path, arguments: &[&str]) -> (bool, String) {
        let ran = Command::new("/usr/bin/git")
            .args(arguments)
            .current_dir(folder)
            .env_clear()
            .envs(self.environment())
            .env_remove("GIT_DIR")
            .output()
            .unwrap();
        let out = String::from_utf8(ran.stdout).unwrap();
        (ran.status.success(), out.trim_end().to_owned())
    }

    fn git(&self, folder: &Path, arguments: &[&str]) -> String {
        let (ok, out) = self.try_git(folder, arguments);
        assert!(ok, "git {arguments:?}: {out}");
        out
    }

    fn commit(&self, folder: &Path, message: &str) {
        self.git(folder, &["add", "-Af"]);
        self.git(folder, &["commit", "-qm", message]);
    }

    fn at_ref(&self, name: &str) -> String {
        self.git(&self.project, &["rev-parse", name])
    }

    fn open(&self) -> Deliveries {
        Deliveries::new(Arc::new(self.store()), tenant(), self.environment())
    }

    fn store(&self) -> SqliteStore {
        SqliteStore::open(&self.root.join("boki.sqlite")).unwrap()
    }

    /// Writes a row over whatever is there.
    async fn save(&self, area: &str, key: &str, body: &str, acceptance: Option<&str>) {
        let store = self.store();
        let row = store.load_row(&tenant(), area, key).await.unwrap();
        let places = acceptance.map(|group| byok_store::runs::Place {
            index: "acceptance".into(),
            group: group.into(),
            at: NOW,
        });
        let change = RowChange {
            area: area.into(),
            key: key.into(),
            expected: row.map(|row| row.revision),
            body: body.into(),
            places: places.into_iter().collect(),
            wake: None,
        };
        write_rows(&store, &tenant(), vec![], vec![change])
            .await
            .unwrap();
    }

    /// Boki dies between the intent and the write.
    fn broken_off(test: &str) -> Self {
        let stage = Self::with_candidate();
        let kill = r#"case "$*" in *update-ref*) kill -9 $PPID; exit 1;; esac"#;
        stage.around("before", kill);
        stage.killed_while_delivering(test);
        stage
    }

    /// From `main` to `task` as they are now.
    fn aim(&self) -> Aim {
        Aim {
            root: text(&self.project),
            common_dir: text(&self.project.join(".git")),
            target: MAIN.into(),
            expected: self.at_ref("main"),
            candidate: self.at_ref("task"),
        }
    }

    fn order(&self, request: &str) -> Order {
        Order {
            request: request.into(),
            task: "task-1".into(),
            acceptance: "acceptance-1".into(),
            repository: Repository {
                host: "github.com".into(),
                id: 7,
            },
            aim: self.aim(),
            place: Some(Place {
                folder: text(&self.project),
                linked: false,
            }),
            checkout: Some(Checkout {
                id: "checkout-1".into(),
                owner: boki_app::git::WorktreeIdentity::identify(
                    &self.task,
                    Path::new(&self.git(&self.task, &["rev-parse", "--absolute-git-dir"])),
                ),
                folder: text(&self.task),
            }),
        }
    }

    async fn preview(&self) -> Preview {
        self.open().preview(self.aim()).await.unwrap()
    }

    /// A piece of shell around each `git` of Boki. In it, `$PPID` is Boki.
    fn around(&self, when: &str, script: &str) {
        fs::write(self.root.join(when), script).unwrap();
    }

    /// From now on nothing is in front of `git`, and the log is empty.
    fn calm(&self) {
        for file in ["before", "after", "log"] {
            let _ = fs::remove_file(self.root.join(file));
        }
    }

    /// The commands since [`Self::calm`] that can change a repository.
    fn writes(&self) -> Vec<String> {
        let log = fs::read_to_string(self.root.join("log")).unwrap_or_default();
        log.lines()
            .filter(|line| !line.contains("--no-optional-locks"))
            .filter(|line| !line.contains("--git-path") && !line.contains("--get-regexp"))
            .map(ToOwned::to_owned)
            .collect()
    }

    /// Everything that a delivery which writes nothing has to leave alone.
    fn everything(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files = vec![];
        let mut open = vec![self.project.clone(), self.task.clone()];
        while let Some(path) = open.pop() {
            let found = fs::symlink_metadata(&path).unwrap();
            if found.is_dir() {
                open.extend(fs::read_dir(&path).unwrap().map(|it| it.unwrap().path()));
            } else if found.is_symlink() {
                let to = fs::read_link(&path).unwrap();
                files.push((path, text(&to).into_bytes()));
            } else {
                let content = fs::read(&path).unwrap();
                files.push((path, content));
            }
        }
        files.sort();
        files
    }

    /// Delivers in a process of its own, which `before` or `after` kills.
    fn killed_while_delivering(&self, test: &str) {
        let ended = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(KILLED, &self.root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(ended.code(), None, "Boki was killed");
        self.calm();
    }
}

const KILLED: &str = "BOKI_TEST_LOCAL_DELIVERY";

/// Runs in the process of [`Stage::killed_while_delivering`] and never returns true elsewhere.
async fn is_the_killed_one() -> bool {
    let Some(root) = std::env::var_os(KILLED) else {
        return false;
    };
    let stage = Stage::at(root.into());
    let done = stage.open().deliver(stage.order("one"), vec![], NOW).await;
    panic!("it lived on: {done:?}");
}

fn tenant() -> TenantId {
    TenantId::new("tenant-boki").unwrap()
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().into()
}

fn write(path: impl AsRef<Path>, text: &str) {
    fs::create_dir_all(path.as_ref().parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}

/// Git compares whole seconds, so it takes more than writing the file again.
fn touch(path: &Path) {
    touch_at(
        path,
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000),
    );
}

fn touch_at(path: &Path, time: SystemTime) {
    let file = fs::File::options().append(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

fn executable(path: &Path) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

async fn until(what: &str, is_so: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !is_so() {
        assert!(Instant::now() < end, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn refused(why: Blocked) -> Outcome {
    Outcome::Refused { why }
}

const NOT_LOOKED: Outcome = Outcome::Unknown {
    why: Unclear::NotLooked,
};

const DELIVERED: Outcome = Outcome::Delivered {
    folder: FolderNow::Candidate,
    found: false,
};

#[tokio::test]
async fn a_preview_says_what_would_happen_and_changes_nothing() {
    let stage = Stage::with_candidate();
    // A `git status` of the user would write that into the index.
    touch(&stage.project.join("other.txt"));
    let before = stage.everything();
    let seen = stage.preview().await;
    assert_eq!(
        seen,
        Preview {
            verdict: Verdict::Ready,
            branch: "main".into(),
            now: Some(stage.at_ref("main")),
            place: stage.order("one").place,
            change: Some(Change {
                commits: 1,
                files: 2,
                added_lines: 2,
                removed_lines: 1,
                binary_files: 0,
            }),
            skips_hook: false,
            files: vec![],
            file_count: 0,
        }
    );
    assert!(stage.everything() == before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delivery_moves_the_branch_and_its_folder_and_nothing_else() {
    let stage = Stage::new();
    // A new name that differs only by case, a folder that becomes a file, and a file that goes.
    write(stage.task.join("a.txt"), "two\n");
    stage.git(&stage.task, &["mv", "Case.txt", "case.txt"]);
    fs::remove_dir_all(stage.task.join("old")).unwrap();
    write(stage.task.join("old"), "a file now\n");
    write(stage.task.join("new.txt"), "new\n");
    stage.commit(&stage.task, "candidate");
    stage.git(&stage.project, &["branch", "bystander"]);
    write(stage.project.join(".git/info/exclude"), "ignored\n");
    write(stage.project.join("ignored"), "mine\n");
    write(stage.project.join("untracked"), "mine\n");
    // The content is the same, so this isn't a change.
    touch(&stage.project.join("a.txt"));
    let config = read(stage.project.join(".git/config"));
    let order = stage.order("one");

    let boki = stage.open();
    let done = boki.deliver(order.clone(), vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, DELIVERED);
    assert_eq!(done.kind, Kind::LocalFastForward);
    assert_eq!(
        (done.aim.clone(), done.place.clone()),
        (order.aim, order.place)
    );
    assert!(done.settled_at >= Some(NOW));

    assert_eq!(stage.at_ref("main"), done.aim.candidate);
    let status = stage.git(&stage.project, &["status", "--porcelain"]);
    assert_eq!(status, "?? untracked");
    let mut names: Vec<_> = fs::read_dir(&stage.project)
        .unwrap()
        .map(|entry| text(&PathBuf::from(entry.unwrap().file_name())))
        .collect();
    names.sort();
    let expected = [
        ".git",
        "a.txt",
        "case.txt",
        "ignored",
        "new.txt",
        "old",
        "other.txt",
        "untracked",
    ];
    assert_eq!(names, expected);
    assert_eq!(read(stage.project.join("a.txt")), "two\n");
    assert_eq!(read(stage.project.join("ignored")), "mine\n");
    assert_eq!(stage.at_ref("bystander"), done.aim.expected);
    assert_eq!(read(stage.project.join(".git/config")), config);
    // The way back.
    assert_eq!(stage.at_ref("main@{1}"), done.aim.expected);
    assert_eq!(boki.of("acceptance-1").await.unwrap().deliveries, [done]);
    assert_eq!(boki.unsettled().await.unwrap(), Default::default());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_target_in_a_linked_worktree_is_updated_there_once_the_user_saw_that() {
    let stage = Stage::with_candidate();
    let linked = stage.root.join("linked");
    let saw_main = stage.order("one");
    stage.git(&stage.project, &["switch", "-qc", "mine"]);
    let add = ["worktree", "add", "-q", linked.to_str().unwrap(), "main"];
    stage.git(&stage.project, &add);

    let boki = stage.open();
    let done = boki.deliver(saw_main, vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, refused(Blocked::PlaceChanged));
    assert_eq!(read(linked.join("a.txt")), "one\n");

    // A project is known by its main folder.
    let aim = Aim {
        root: text(&linked),
        ..stage.aim()
    };
    let seen = boki.preview(aim).await.unwrap();
    assert_eq!(seen.verdict, Verdict::Blocked(Blocked::RepositoryChanged));

    let place = stage.preview().await.place;
    let there = Place {
        folder: text(&linked),
        linked: true,
    };
    assert_eq!(place, Some(there));
    let order = Order {
        place,
        ..stage.order("two")
    };
    let done = boki.deliver(order, vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, DELIVERED);
    assert_eq!(stage.git(&linked, &["status", "--porcelain"]), "");
    assert_eq!(read(linked.join("a.txt")), "two\n");
    assert_eq!(read(stage.project.join("a.txt")), "one\n");
    assert_eq!(stage.git(&stage.project, &["status", "--porcelain"]), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_target_that_is_checked_out_nowhere_moves_without_a_file() {
    let stage = Stage::with_candidate();
    stage.git(&stage.project, &["switch", "-q", "--detach"]);
    // It isn't the folder of the target, so its changes don't matter.
    write(stage.project.join("a.txt"), "mine\n");
    assert_eq!(stage.preview().await.place, None);
    let order = Order {
        place: None,
        ..stage.order("one")
    };
    let done = stage.open().deliver(order, vec![], NOW).await.unwrap();
    let only_the_branch = Outcome::Delivered {
        folder: FolderNow::NotCheckedOut,
        found: false,
    };
    assert_eq!(done.outcome, only_the_branch);
    assert_eq!(stage.at_ref("main"), done.aim.candidate);
    assert_eq!(stage.at_ref("HEAD"), done.aim.expected);
    assert_eq!(read(stage.project.join("a.txt")), "mine\n");
    assert!(!stage.project.join("new.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_target_that_moved_since_the_user_looked_stays_where_it_is() {
    let stage = Stage::with_candidate();
    let boki = stage.open();
    let old = stage.order("one");
    assert_eq!(stage.preview().await.verdict, Verdict::Ready);
    write(stage.project.join("other.txt"), "mine\n");
    stage.commit(&stage.project, "elsewhere");
    let moved = stage.at_ref("main");
    let done = boki.deliver(old, vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, refused(Blocked::NotFastForward));
    assert_eq!(stage.at_ref("main"), moved);

    // Also where a fast-forward would still do, because it was accepted on another base.
    let stage = Stage::with_candidate();
    let first = stage.at_ref("task");
    write(stage.task.join("a.txt"), "three\n");
    stage.commit(&stage.task, "second");
    let old = stage.order("one");
    stage.git(&stage.project, &["merge", "-q", "--ff-only", &first]);
    let done = stage.open().deliver(old, vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, refused(Blocked::TargetMoved));
    assert_eq!(stage.at_ref("main"), first);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_branch_has_already_is_recorded_without_a_write() {
    let stage = Stage::with_candidate();
    let order = stage.order("one");
    stage.git(&stage.project, &["merge", "-q", "--ff-only", "task"]);
    assert_eq!(stage.preview().await.verdict, Verdict::UpToDate);
    stage.calm();
    let done = stage.open().deliver(order, vec![], NOW).await.unwrap();
    let found = Outcome::Delivered {
        folder: FolderNow::Candidate,
        found: true,
    };
    assert_eq!(done.outcome, found);
    assert_eq!(stage.writes(), [""; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_is_gone_keeps_no_delivery_open() {
    let stage = Stage::with_candidate();
    let gone = stage.root.join("gone");
    let base = stage.at_ref("main");
    stage.git(&stage.project, &["switch", "-q", "--detach"]);
    let add = ["worktree", "add", "-q", gone.to_str().unwrap(), "main"];
    stage.git(&stage.project, &add);
    stage.git(&gone, &["merge", "-q", "--ff-only", "task"]);
    fs::remove_dir_all(gone).unwrap();
    let boki = stage.open();
    for request in ["one", "two"] {
        let mut order = stage.order(request);
        order.aim.expected = base.clone();
        let done = boki.deliver(order, vec![], NOW).await.unwrap();
        let found = Outcome::Delivered {
            folder: FolderNow::Missing,
            found: true,
        };
        assert_eq!(done.outcome, found);
    }
}

/// Something about the repository, and what it has to be refused for.
type Case = (Blocked, fn(&Stage));

#[tokio::test(flavor = "multi_thread")]
async fn a_repository_that_isn_t_ready_is_refused_and_stays_as_it_is() {
    let cases: [Case; 20] = [
        (Blocked::TargetMissing, |stage| {
            stage.git(&stage.project, &["branch", "-qm", "main", "Main2"]);
        }),
        (Blocked::TargetIsAlias, |stage| {
            stage.git(&stage.project, &["branch", "-qm", "main", "trunk"]);
            let alias = ["symbolic-ref", MAIN, "refs/heads/trunk"];
            stage.git(&stage.project, &alias);
        }),
        // Both make the candidate look like a child of a commit that it doesn't have.
        (Blocked::NotFastForward, |stage| {
            write(stage.project.join("other.txt"), "mine\n");
            stage.commit(&stage.project, "elsewhere");
            stage.git(&stage.project, &["replace", "--graft", "task", "main"]);
        }),
        (Blocked::NotFastForward, |stage| {
            write(stage.project.join("other.txt"), "mine\n");
            stage.commit(&stage.project, "elsewhere");
            let graft = format!("{} {}\n", stage.at_ref("task"), stage.at_ref("main"));
            write(stage.project.join(".git/info/grafts"), &graft);
        }),
        (Blocked::PlaceMissing, |stage| {
            let gone = stage.root.join("gone");
            stage.git(&stage.project, &["switch", "-q", "--detach"]);
            let add = ["worktree", "add", "-q", gone.to_str().unwrap(), "main"];
            stage.git(&stage.project, &add);
            fs::remove_dir_all(gone).unwrap();
        }),
        (Blocked::CheckedOutTwice, |stage| {
            let twice = stage.root.join("twice");
            let add = ["worktree", "add", "-qf", twice.to_str().unwrap(), "main"];
            stage.git(&stage.project, &add);
        }),
        (Blocked::OperationInProgress, |stage| {
            stage.git(&stage.project, &["switch", "-qc", "side"]);
            write(stage.project.join("side.txt"), "side\n");
            stage.commit(&stage.project, "side");
            stage.git(&stage.project, &["switch", "-q", "main"]);
            let merge = [
                "merge",
                "-q",
                "--no-ff",
                "--no-commit",
                "-s",
                "ours",
                "side",
            ];
            stage.git(&stage.project, &merge);
        }),
        // Its folder shows no branch meanwhile.
        (Blocked::OperationInProgress, |stage| {
            let rebase = ["rebase", "-q", "--exec", "false", "--root"];
            stage.try_git(&stage.project, &rebase);
            assert!(stage.project.join(".git/rebase-merge").exists());
        }),
        (Blocked::Locked, |stage| {
            write(stage.project.join(".git/index.lock"), "");
        }),
        (Blocked::Dirty, |stage| {
            write(stage.project.join("a.txt"), "mine\n");
        }),
        // Not in the change, and staged.
        (Blocked::Dirty, |stage| {
            write(stage.project.join("other.txt"), "mine\n");
            stage.git(&stage.project, &["add", "other.txt"]);
        }),
        (Blocked::Overlooked, |stage| {
            let overlook = ["update-index", "--assume-unchanged", "a.txt"];
            stage.git(&stage.project, &overlook);
            write(stage.project.join("a.txt"), "mine\n");
        }),
        (Blocked::Overlooked, |stage| {
            let overlook = ["update-index", "--skip-worktree", "a.txt"];
            stage.git(&stage.project, &overlook);
            write(stage.project.join("a.txt"), "mine\n");
        }),
        // Neither is tracked.
        (Blocked::Filter, |stage| {
            write(stage.project.join(".gitattributes"), "*.txt filter=lfs\n");
        }),
        (Blocked::Filter, |stage| {
            let attributes = stage.project.join(".git/info/attributes");
            write(attributes, "*.txt filter=lfs\n");
        }),
        (Blocked::Filter, |stage| {
            write(stage.task.join(".gitattributes"), "*.bin filter=lfs\n");
            write(stage.task.join("big.bin"), "pointer\n");
            stage.commit(&stage.task, "large file");
        }),
        (Blocked::Submodule, |stage| {
            let link = format!("160000,{},sub", stage.at_ref("main"));
            let add = ["update-index", "--add", "--cacheinfo", &link];
            stage.git(&stage.task, &add);
            stage.git(&stage.task, &["commit", "-qm", "submodule"]);
        }),
        (Blocked::SameName, |stage| {
            add_names(stage, ["Twice.txt", "twice.txt"]);
        }),
        (Blocked::SameName, |stage| {
            add_names(stage, ["Twice", "twice/file"]);
        }),
        (Blocked::CandidateMissing, |stage| {
            let blob = stage.git(&stage.task, &["rev-parse", "HEAD:new.txt"]);
            let object = format!(".git/objects/{}/{}", &blob[..2], &blob[2..]);
            fs::remove_file(stage.project.join(object)).unwrap();
        }),
    ];
    let mut running = tokio::task::JoinSet::new();
    for (why, prepare) in cases {
        running.spawn(is_refused(why, prepare));
    }
    while let Some(done) = running.join_next().await {
        done.unwrap();
    }
}

async fn is_refused(why: Blocked, prepare: fn(&Stage)) {
    let stage = Stage::with_candidate();
    let base = stage.at_ref("main");
    prepare(&stage);
    let aim = Aim {
        root: text(&stage.project),
        common_dir: text(&stage.project.join(".git")),
        target: MAIN.into(),
        expected: base,
        candidate: stage.at_ref("task"),
    };
    let before = stage.everything();
    let boki = stage.open();
    let seen = boki.preview(aim.clone()).await;
    let seen = seen.unwrap_or_else(|error| panic!("{why:?}: {error}"));
    assert_eq!(seen.verdict, Verdict::Blocked(why));
    let order = Order {
        aim,
        ..stage_order(&stage, seen.place)
    };
    let done = boki.deliver(order, vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, refused(why));
    assert!(stage.everything() == before, "{why:?}");
}

/// A commit with names that this disk may not be able to tell apart.
fn add_names(stage: &Stage, names: [&str; 2]) {
    let blob = stage.git(&stage.task, &["rev-parse", "HEAD:a.txt"]);
    for name in names {
        let link = format!("100644,{blob},{name}");
        let add = ["update-index", "--add", "--cacheinfo", &link];
        stage.git(&stage.task, &add);
    }
    stage.git(&stage.task, &["commit", "-qm", "two names"]);
}

/// An order that doesn't ask Git where `main` is.
fn stage_order(stage: &Stage, place: Option<Place>) -> Order {
    let id = "0123456789012345678901234567890123456789";
    Order {
        request: "one".into(),
        task: "task-1".into(),
        acceptance: "acceptance-1".into(),
        repository: Repository {
            host: "github.com".into(),
            id: 7,
        },
        aim: Aim {
            root: text(&stage.project),
            common_dir: text(&stage.project.join(".git")),
            target: MAIN.into(),
            expected: id.into(),
            candidate: id.into(),
        },
        place,
        checkout: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_git_does_not_track_are_never_overwritten() {
    fn ignore(stage: &Stage) {
        write(stage.project.join(".git/info/exclude"), "new*\n");
    }
    // What the candidate adds, what is found in its way, and how that gets there.
    type Case = (&'static str, &'static str, fn(&Stage));
    let cases: [Case; 5] = [
        ("new.txt", "new.txt", |stage| {
            write(stage.project.join("new.txt"), "mine\n");
        }),
        ("new.txt", "new.txt", |stage| {
            ignore(stage);
            write(stage.project.join("new.txt"), "mine\n");
        }),
        // Git would remove all of the folder.
        ("new.txt", "new.txt/deep/mine", |stage| {
            ignore(stage);
            write(stage.project.join("new.txt/deep/mine"), "mine\n");
        }),
        ("new/file", "new", |stage| {
            ignore(stage);
            write(stage.project.join("new"), "mine\n");
        }),
        ("new/file", "new", |stage| {
            ignore(stage);
            fs::create_dir(stage.root.join("outside")).unwrap();
            symlink(stage.root.join("outside"), stage.project.join("new")).unwrap();
        }),
    ];
    for (added, found, prepare) in cases {
        let stage = Stage::new();
        write(stage.task.join(added), "new\n");
        write(stage.task.join("a.txt"), "two\n");
        stage.commit(&stage.task, "candidate");
        prepare(&stage);
        let before = stage.everything();
        let seen = stage.preview().await;
        assert_eq!(seen.verdict, Verdict::Blocked(Blocked::InTheWay));
        assert_eq!((seen.files, seen.file_count), (vec![found.into()], 1));
        let done = stage
            .open()
            .deliver(stage.order("one"), vec![], NOW)
            .await
            .unwrap();
        assert_eq!(done.outcome, refused(Blocked::InTheWay));
        assert!(stage.everything() == before, "{found}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_hook_runs_and_one_that_could_forbid_the_change_is_not_passed_by() {
    let stage = Stage::new();
    // The hooks are tracked, so the candidate brings its own.
    stage.git(&stage.project, &["config", "core.hooksPath", ".hooks"]);
    let ran = stage.root.join("ran");
    let hook = |folder: &Path, name: &str| {
        let file = folder.join(".hooks").join(name);
        write(
            &file,
            &format!("#!/bin/sh\necho {name} >> '{}'\n", ran.display()),
        );
        executable(&file);
    };
    write(stage.task.join("a.txt"), "two\n");
    for name in ["post-merge", "post-index-change", "post-checkout"] {
        hook(&stage.task, name);
    }
    stage.git(&stage.task, &["config", "core.hooksPath", "/dev/null"]);
    stage.commit(&stage.task, "candidate");
    stage.git(&stage.task, &["config", "core.hooksPath", ".hooks"]);
    write(stage.project.join(".git/info/exclude"), ".hooks\n");
    assert!(!stage.preview().await.skips_hook);

    // Outside of the change, so that they are there before.
    let own = stage.root.join("own");
    hook(&own, "post-merge");
    hook(&own, "reference-transaction");
    let hooks = text(&own.join(".hooks"));
    stage.git(&stage.project, &["config", "core.hooksPath", &hooks]);
    let _ = fs::remove_file(&ran);
    let boki = stage.open();
    let done = boki.deliver(stage.order("one"), vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, refused(Blocked::Hook));
    assert_eq!(stage.at_ref("main"), done.aim.expected);

    fs::remove_file(own.join(".hooks/reference-transaction")).unwrap();
    // A newer Git takes them from here, too.
    let event = ["config", "hook.guard.event", "reference-transaction"];
    stage.git(&stage.project, &event);
    assert_eq!(
        stage.preview().await.verdict,
        Verdict::Blocked(Blocked::Hook)
    );
    stage.git(&stage.project, &["config", "--unset", "hook.guard.event"]);

    // Git runs this one for each index that it writes.
    hook(&own, "post-index-change");
    assert!(stage.preview().await.skips_hook);
    let done = boki.deliver(stage.order("two"), vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, DELIVERED);
    assert!(!ran.exists(), "{}", read(ran));
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_crash_before_the_write_nothing_is_written_for_that_request() {
    if is_the_killed_one().await {
        return;
    }
    let stage = Stage::with_candidate();
    let order = stage.order("one");
    let before = stage.everything();
    // Right before the first command that writes.
    let kill = r#"case "$*" in *update-ref*) kill -9 $PPID; exit 1;; esac"#;
    stage.around("before", kill);
    stage.killed_while_delivering(
        "after_a_crash_before_the_write_nothing_is_written_for_that_request",
    );

    let boki = stage.open();
    let open = boki.unsettled().await.unwrap().deliveries;
    assert_eq!(open.len(), 1);
    assert_eq!((&*open[0].request, open[0].outcome), ("one", NOT_LOOKED));
    // Nobody else writes to this branch before somebody looked.
    let other = boki.deliver(stage.order("two"), vec![], NOW).await;
    assert!(
        matches!(other, Err(DeliveryError::Busy { request: Some(request) }) if request == "one")
    );

    let done = boki.deliver(order.clone(), vec![], NOW).await.unwrap();
    let nothing = Outcome::NotDelivered {
        branch: BranchNow::Expected,
        folder: FolderNow::Expected,
    };
    assert_eq!(done.outcome, nothing);
    assert_eq!(boki.deliver(order, vec![], NOW).await.unwrap(), done);
    assert_eq!(stage.writes(), [""; 0]);
    assert!(stage.everything() == before);

    // The user pressed again.
    let again = boki
        .deliver(stage.order("three"), vec![], NOW)
        .await
        .unwrap();
    assert_eq!(again.outcome, DELIVERED);
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_crash_before_the_receipt_the_delivery_is_found_and_not_repeated() {
    if is_the_killed_one().await {
        return;
    }
    let stage = Stage::with_candidate();
    let order = stage.order("one");
    // The branch has moved, and Boki never hears of it.
    let kill = r#"case "$*" in *update-ref*) kill -9 $PPID;; esac"#;
    stage.around("after", kill);
    stage.killed_while_delivering(
        "after_a_crash_before_the_receipt_the_delivery_is_found_and_not_repeated",
    );
    assert_eq!(stage.at_ref("main"), order.aim.candidate);
    let before = stage.everything();

    let boki = stage.open();
    let done = boki.reconcile("one", NOW).await.unwrap();
    let found = Outcome::Delivered {
        folder: FolderNow::Candidate,
        found: true,
    };
    assert_eq!(done.outcome, found);
    assert_eq!(boki.deliver(order, vec![], NOW).await.unwrap(), done);
    assert_eq!(stage.writes(), [""; 0]);
    assert!(stage.everything() == before);
    let left = boki
        .cleanup("checkout-1", &done.aim.candidate, NOW)
        .await
        .unwrap();
    assert_eq!(left.unwrap().request, "one");
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_crash_between_the_files_and_the_branch_both_are_told_apart() {
    if is_the_killed_one().await {
        return;
    }
    let stage = Stage::with_candidate();
    let order = stage.order("one");
    let kill = r#"case "$*" in *read-tree*) kill -9 $PPID;; esac"#;
    stage.around("after", kill);
    stage.killed_while_delivering(
        "after_a_crash_between_the_files_and_the_branch_both_are_told_apart",
    );

    let boki = stage.open();
    let done = boki.reconcile("one", NOW).await.unwrap();
    let ahead = Outcome::NotDelivered {
        branch: BranchNow::Expected,
        folder: FolderNow::Candidate,
    };
    assert_eq!(done.outcome, ahead);
    assert_eq!(stage.writes(), [""; 0]);
    assert_eq!(
        boki.cleanup("checkout-1", &done.aim.candidate, NOW)
            .await
            .unwrap(),
        None
    );
    // What the user can do.
    let merge = ["merge", "-q", "--ff-only", &order.aim.candidate];
    stage.git(&stage.project, &merge);
    assert_eq!(stage.git(&stage.project, &["status", "--porcelain"]), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_that_moved_without_its_folder_is_told_and_not_repaired() {
    if is_the_killed_one().await {
        return;
    }
    let stage = Stage::with_candidate();
    let kill = r#"case "$*" in *update-ref*) kill -9 $PPID; exit 1;; esac"#;
    stage.around("before", kill);
    stage
        .killed_while_delivering("a_branch_that_moved_without_its_folder_is_told_and_not_repaired");
    stage.git(&stage.project, &["update-ref", MAIN, "task"]);
    let before = stage.everything();

    let done = stage.open().reconcile("one", NOW).await.unwrap();
    let behind = Outcome::Delivered {
        folder: FolderNow::Expected,
        found: true,
    };
    assert_eq!(done.outcome, behind);
    assert!(stage.everything() == before);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_git_only_wrote_in_part_are_told() {
    // As with a full disk: a new file is there, and the index isn't.
    let stage = Stage::with_candidate();
    let order = stage.order("one");
    let part = r#"case "$*" in *read-tree*) echo new > new.txt; exit 128;; esac"#;
    stage.around("before", part);
    let done = stage.open().deliver(order, vec![], NOW).await.unwrap();
    let part = Outcome::NotDelivered {
        branch: BranchNow::Expected,
        folder: FolderNow::Changed,
    };
    assert_eq!(done.outcome, part);
    assert_eq!(stage.at_ref("main"), done.aim.expected);
    // And without a trace of it, it is a refusal.
    let stage = Stage::with_candidate();
    stage.around("before", r#"case "$*" in *read-tree*) exit 128;; esac"#);
    let done = stage
        .open()
        .deliver(stage.order("one"), vec![], NOW)
        .await
        .unwrap();
    assert_eq!(done.outcome, refused(Blocked::GitRefused));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unfinished_git_command_leaves_the_outcome_unknown() {
    if is_the_killed_one().await {
        return;
    }
    let stage = Stage::broken_off("an_unfinished_git_command_leaves_the_outcome_unknown");
    let boki = stage.open();
    for lock in ["index.lock", "HEAD.lock", "refs/heads/main.lock"] {
        let lock = stage.project.join(".git").join(lock);
        write(&lock, "");
        let seen = boki.reconcile("one", NOW).await.unwrap();
        let locked = Outcome::Unknown {
            why: Unclear::Locked,
        };
        assert_eq!((seen.outcome, seen.settled_at), (locked, None), "{lock:?}");
        // The reason is there for a list, too.
        assert_eq!(boki.unsettled().await.unwrap().deliveries, [seen]);
        fs::remove_file(lock).unwrap();
    }
    let seen = boki.reconcile("one", NOW).await.unwrap();
    assert!(matches!(seen.outcome, Outcome::NotDelivered { .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_candidate_that_is_gone_keeps_no_delivery_open() {
    if is_the_killed_one().await {
        return;
    }
    let stage = Stage::broken_off("a_candidate_that_is_gone_keeps_no_delivery_open");
    let task = text(&stage.task);
    for arguments in [
        &["worktree", "remove", "--force", &task][..],
        &["branch", "-qD", "task"],
        &["reflog", "expire", "--expire=now", "--all"],
        &["gc", "-q", "--prune=now"],
    ] {
        stage.git(&stage.project, arguments);
    }
    let done = stage.open().reconcile("one", NOW).await.unwrap();
    // Whether the write had begun can't be told any more.
    let nothing = Outcome::NotDelivered {
        branch: BranchNow::Expected,
        folder: FolderNow::Changed,
    };
    assert_eq!(done.outcome, nothing);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_can_close_what_stays_unknown_and_that_is_no_delivery() {
    if is_the_killed_one().await {
        return;
    }
    const NAME: &str = "the_user_can_close_what_stays_unknown_and_that_is_no_delivery";
    let close = || Close {
        request: "one".into(),
    };
    let stage = Stage::broken_off(NAME);
    let lock = stage.project.join(".git/index.lock");
    write(&lock, "");
    let before = stage.everything();
    let boki = stage.open();
    let closed = boki.close(close(), NOW).await.unwrap();
    let why = Unclear::Locked;
    assert_eq!(closed.outcome, Outcome::Closed { why });
    assert_eq!(closed.settled_at, Some(NOW));
    assert_eq!(boki.close(close(), NOW + 1).await.unwrap(), closed);
    assert_eq!(
        boki.cleanup("checkout-1", &closed.aim.candidate, NOW)
            .await
            .unwrap(),
        None
    );
    assert_eq!(stage.writes(), [""; 0]);
    assert!(stage.everything() == before);
    // The branch is free for the next one.
    fs::remove_file(lock).unwrap();
    let order = stage.order("two");
    let next = boki.deliver(order, vec![], NOW).await.unwrap();
    assert_eq!(next.outcome, DELIVERED);

    // Also when there is no repository any more.
    let stage = Stage::broken_off(NAME);
    fs::rename(stage.project.join(".git"), stage.root.join("moved")).unwrap();
    let closed = stage.open().close(close(), NOW).await.unwrap();
    let why = Unclear::RepositoryChanged;
    assert_eq!(closed.outcome, Outcome::Closed { why });

    // What the last look finds is worth more.
    let stage = Stage::broken_off(NAME);
    let seen = stage.open().close(close(), NOW).await.unwrap();
    assert!(matches!(seen.outcome, Outcome::NotDelivered { .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_appears_after_the_first_look_still_stops_the_write() {
    let stage = Stage::with_candidate();
    write(stage.project.join(".git/info/exclude"), "new.txt\n");
    let order = stage.order("one");
    let appears = r#"case "$*" in *update-ref*) echo mine > new.txt;; esac"#;
    stage.around("before", appears);
    let done = stage.open().deliver(order, vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, refused(Blocked::InTheWay));
    assert_eq!(read(stage.project.join("new.txt")), "mine\n");
    assert_eq!(read(stage.project.join("a.txt")), "one\n");
    // The branch is free again, and where it was.
    assert_eq!(stage.at_ref("main"), done.aim.expected);
    stage.git(&stage.project, &["update-ref", MAIN, "task"]);
}

/// A filter program that an agent has set up, for a tracked file that isn't in the change. Git would
/// run it for a mere `git status`.
fn set_up_filter(stage: &Stage, ran: &Path) {
    let program = format!("touch '{}'; cat", ran.display());
    let set = ["config", "filter.own.clean", &program];
    stage.git(&stage.project, &set);
    let attributes = stage.project.join(".git/info/attributes");
    write(attributes, "other.txt filter=own\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filter_never_runs_and_what_only_it_could_compare_is_refused() {
    let ran = |stage: &Stage| stage.root.join("ran");
    let file = |stage: &Stage| stage.project.join("other.txt");
    let stage = Stage::with_candidate();
    set_up_filter(&stage, &ran(&stage));
    touch(&file(&stage));
    let seen = stage.preview().await;
    assert_eq!(seen.verdict, Verdict::Blocked(Blocked::Filter));
    assert_eq!(seen.files, [PathBuf::from("other.txt")]);
    let boki = stage.open();
    let done = boki.deliver(stage.order("one"), vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, refused(Blocked::Filter));
    assert_eq!(stage.at_ref("main"), done.aim.expected);
    assert!(!ran(&stage).exists());

    // Not in doubt once Git has compared it. The index has to be newer than the file for that.
    stage.git(&stage.project, &["update-index", "-q", "--refresh"]);
    fs::remove_file(ran(&stage)).unwrap();
    let done = boki.deliver(stage.order("two"), vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, DELIVERED);
    assert!(!ran(&stage).exists());

    // After the first look. What Boki tells Git about touched files leaves this one out.
    let late = |stage: &Stage, step: &str| {
        let file = file(stage);
        let touch = format!("touch -t 200101010000 '{}'", file.display());
        format!(r#"case "$*" in *{step}*) {touch};; esac"#)
    };
    let stage = Stage::with_candidate();
    set_up_filter(&stage, &ran(&stage));
    stage.around("before", &late(&stage, "update-ref"));
    touch(&file(&stage));
    stage.git(&stage.project, &["update-index", "-q", "--refresh"]);
    fs::remove_file(ran(&stage)).unwrap();
    let done = stage.open().deliver(stage.order("one"), vec![], NOW).await;
    assert_eq!(done.unwrap().outcome, refused(Blocked::Filter));
    assert!(!ran(&stage).exists());

    // While Boki writes: the look afterwards doesn't run it, and doesn't call the folder clean.
    let stage = Stage::with_candidate();
    set_up_filter(&stage, &ran(&stage));
    touch(&file(&stage));
    stage.git(&stage.project, &["update-index", "-q", "--refresh"]);
    fs::remove_file(ran(&stage)).unwrap();
    stage.around("after", &late(&stage, "read-tree"));
    let done = stage.open().deliver(stage.order("one"), vec![], NOW).await;
    let unsure = Outcome::Delivered {
        folder: FolderNow::Changed,
        found: false,
    };
    assert_eq!(done.unwrap().outcome, unsure);
    assert!(!ran(&stage).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_as_new_as_the_index_is_in_doubt_too() {
    let stage = Stage::with_candidate();
    let ran = stage.root.join("ran");
    set_up_filter(&stage, &ran);
    // Git compares the content of such a file, and without the filter it is the same.
    let same = SystemTime::now() + Duration::from_secs(5);
    touch_at(&stage.project.join("other.txt"), same);
    // It has this time from here on.
    stage.git(&stage.project, &["update-index", "-q", "--refresh"]);
    touch_at(&stage.project.join(".git/index"), same);
    fs::remove_file(&ran).unwrap();
    assert_eq!(
        stage.preview().await.verdict,
        Verdict::Blocked(Blocked::Filter)
    );
    assert!(!ran.exists());
}

/// Stops `git` where it is about to update the files, until the file `go` is there.
const HOLD: &str = r#"case "$*" in *read-tree*)
    touch "$here/held"; while [ -d "$here/bin" ] && [ ! -f "$here/go" ]; do sleep 0.02; done;; esac"#;

#[tokio::test(flavor = "multi_thread")]
async fn of_two_deliveries_to_one_branch_one_wins_and_the_other_is_told() {
    let stage = Stage::with_candidate();
    stage.around("before", HOLD);
    let boki = stage.open();
    let first = stage.order("one");
    let running = tokio::spawn({
        let (boki, first) = (boki.clone(), first.clone());
        async move { boki.deliver(first, vec![], NOW).await }
    });
    until("the first one writes", || stage.root.join("held").exists()).await;

    let open = boki.unsettled().await.unwrap().deliveries;
    assert!(open[0].running);
    let second = boki.deliver(stage.order("two"), vec![], NOW).await;
    assert!(
        matches!(second, Err(DeliveryError::Busy { request: Some(request) }) if request == "one")
    );
    // The same request again gets the same answer. Whoever asked first has gone meanwhile.
    let again = tokio::spawn({
        let (boki, first) = (boki.clone(), first.clone());
        async move { boki.deliver(first, vec![], NOW).await }
    });
    running.abort();
    write(stage.root.join("go"), "");
    let done = again.await.unwrap().unwrap();
    assert_eq!(done.outcome, DELIVERED);

    let count = |what: &str| stage.writes().iter().filter(|it| it.contains(what)).count();
    assert_eq!((count("update-ref"), count("read-tree")), (1, 1));
    let mut other = first;
    other.acceptance = "acceptance-2".into();
    let reused = boki.deliver(other, vec![], NOW).await;
    assert!(matches!(reused, Err(DeliveryError::RequestReused)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_boki_neither_settles_nor_closes_what_the_first_one_writes() {
    let stage = Stage::with_candidate();
    stage.around("before", HOLD);
    let first = stage.open();
    let order = stage.order("one");
    let running = tokio::spawn(async move { first.deliver(order, vec![], NOW).await });
    until("the first one writes", || stage.root.join("held").exists()).await;

    let second = stage.open();
    let seen = second.reconcile("one", NOW).await.unwrap();
    assert_eq!((seen.outcome, seen.running), (NOT_LOOKED, true));
    let close = Close {
        request: "one".into(),
    };
    let closed = second.close(close, NOW).await;
    assert!(matches!(closed, Err(DeliveryError::Busy { .. })));
    write(stage.root.join("go"), "");
    let done = running.await.unwrap().unwrap();
    assert_eq!(done.outcome, DELIVERED);
    assert_eq!(second.reconcile("one", NOW).await.unwrap(), done);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_git_command_that_outlives_boki_is_waited_for() {
    if is_the_killed_one().await {
        return;
    }
    let stage = Stage::with_candidate();
    // Boki dies, and the command goes on only later. It has no lock of Git yet.
    let outlive = format!("case \"$*\" in *read-tree*) kill -9 $PPID;; esac\n{HOLD}");
    stage.around("before", &outlive);
    stage.killed_while_delivering("a_git_command_that_outlives_boki_is_waited_for");
    let boki = stage.open();
    let seen = boki.reconcile("one", NOW).await.unwrap();
    assert_eq!((seen.outcome, seen.running), (NOT_LOOKED, true));
    write(stage.root.join("go"), "");
    until("the files are written", || {
        // Git removes the old one first.
        fs::read_to_string(stage.project.join("a.txt")).is_ok_and(|it| it == "two\n")
    })
    .await;
    let done = boki.reconcile("one", NOW).await.unwrap();
    let ahead = Outcome::NotDelivered {
        branch: BranchNow::Expected,
        folder: FolderNow::Candidate,
    };
    assert_eq!(done.outcome, ahead);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_of_the_branch_that_outlives_boki_is_waited_for() {
    if is_the_killed_one().await {
        return;
    }
    let stage = Stage::with_candidate();
    let hold = HOLD.replace("read-tree", "update-ref");
    let outlive = format!("case \"$*\" in *update-ref*) kill -9 $PPID;; esac\n{hold}");
    stage.around("after", &outlive);
    stage.killed_while_delivering("a_move_of_the_branch_that_outlives_boki_is_waited_for");
    let boki = stage.open();
    let close = || Close {
        request: "one".into(),
    };
    let closed = boki.close(close(), NOW).await;
    assert!(matches!(closed, Err(DeliveryError::Busy { .. })));
    write(stage.root.join("go"), "");
    let done = boki.close(close(), NOW).await.unwrap();
    let found = Outcome::Delivered {
        folder: FolderNow::Candidate,
        found: true,
    };
    assert_eq!(done.outcome, found);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_waits_for_what_the_same_boki_does_in_the_repository() {
    if is_the_killed_one().await {
        return;
    }
    const NAME: &str = "a_look_waits_for_what_the_same_boki_does_in_the_repository";
    let stage = Stage::broken_off(NAME);
    stage.git(&stage.project, &["branch", "other"]);
    stage.around("before", &HOLD.replace("read-tree", "update-ref"));
    let boki = stage.open();
    let mut order = stage.order("two");
    order.aim.target = "refs/heads/other".into();
    order.place = None;
    let other = tokio::spawn({
        let boki = boki.clone();
        async move { boki.deliver(order, vec![], NOW).await }
    });
    until("the other one writes", || stage.root.join("held").exists()).await;
    let look = tokio::spawn({
        let boki = boki.clone();
        async move { boki.reconcile("one", NOW).await }
    });
    // Longer than another Boki would be waited for.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!look.is_finished());
    write(stage.root.join("go"), "");
    let seen = look.await.unwrap().unwrap();
    assert!(!seen.running);
    assert!(matches!(seen.outcome, Outcome::NotDelivered { .. }));
    let other = other.await.unwrap().unwrap();
    assert!(matches!(other.outcome, Outcome::Delivered { .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn another_spelling_of_the_repository_is_the_same_branch() {
    if is_the_killed_one().await {
        return;
    }
    let stage = Stage::broken_off("another_spelling_of_the_repository_is_the_same_branch");
    let link = stage.root.join("link");
    symlink(stage.project.join(".git"), &link).unwrap();
    let mut order = stage.order("two");
    order.aim.common_dir = text(&link);
    let other = stage.open().deliver(order, vec![], NOW).await;
    assert!(
        matches!(&other, Err(DeliveryError::Busy { request: Some(request) }) if request == "one"),
        "{other:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_that_changed_since_the_acceptance_stops_the_delivery() {
    let stage = Stage::with_candidate();
    stage.save("test.head", "task-1", "{}", None).await;
    let accepted = || RowCheck {
        area: "test.head".into(),
        key: "task-1".into(),
        revision: 1,
    };
    // Such as a check that failed meanwhile.
    stage.save("test.head", "task-1", "{ }", None).await;
    let boki = stage.open();
    stage.calm();
    let late = boki
        .deliver(stage.order("one"), vec![accepted()], NOW)
        .await;
    assert!(matches!(late, Err(DeliveryError::AcceptanceChanged)));
    assert_eq!(stage.writes(), [""; 0]);
    assert_eq!(boki.of("acceptance-1").await.unwrap(), Default::default());
    let mut now = accepted();
    now.revision = 2;
    let done = boki.deliver(stage.order("one"), vec![now], NOW).await;
    assert_eq!(done.unwrap().outcome, DELIVERED);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_the_repository_brings_never_runs() {
    let stage = Stage::with_candidate();
    let ran = stage.root.join("ran");
    let brought = format!(
        "#!/bin/sh\necho \"$0\" >> '{}'\nexec /usr/bin/git \"$@\"\n",
        ran.display()
    );
    let bin = "node_modules/.bin";
    for folder in [&stage.project, &stage.task] {
        for name in ["git".into(), format!("{bin}/git")] {
            write(folder.join(&name), &brought);
            executable(&folder.join(name));
        }
    }
    // Git runs this one to hear what has changed.
    let monitor = text(&stage.project.join("git"));
    let set = ["config", "core.fsmonitor", &monitor];
    stage.git(&stage.project, &set);
    let project = stage.project.display();
    let task = stage.task.display();
    // One that is outside, and only leads back in.
    let link = stage.root.join("links");
    fs::create_dir(&link).unwrap();
    symlink(stage.project.join(bin).join("git"), link.join("git")).unwrap();
    let link = link.display();
    let path = format!(":.:{bin}:./{bin}:{project}/{bin}:{task}:{link}:/usr/bin:/bin");
    let environment = stage.environment_with(&path);
    let boki = Deliveries::new(Arc::new(stage.store()), tenant(), environment);
    let order = stage.order("one");
    let _ = fs::remove_file(&ran);
    assert_eq!(
        boki.preview(order.aim.clone()).await.unwrap().verdict,
        Verdict::Ready
    );
    let done = boki.deliver(order, vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, DELIVERED);
    boki.cleanup("checkout-1", &done.aim.candidate, NOW)
        .await
        .unwrap();
    assert!(!ran.exists(), "{}", read(&ran));
}

#[tokio::test(flavor = "multi_thread")]
async fn while_the_files_change_nobody_moves_the_branch_or_leaves_it() {
    let stage = Stage::with_candidate();
    stage.around("before", HOLD);
    let boki = stage.open();
    let order = stage.order("one");
    let running = tokio::spawn(async move { boki.deliver(order, vec![], NOW).await });
    until("it writes", || stage.root.join("held").exists()).await;
    let project = &stage.project;
    assert!(!stage.try_git(project, &["update-ref", MAIN, "task"]).0);
    assert!(!stage.try_git(project, &["switch", "-qc", "away"]).0);
    write(stage.root.join("go"), "");
    let done: Delivery = running.await.unwrap().unwrap();
    assert_eq!(done.outcome, DELIVERED);
    assert_eq!(stage.git(project, &["symbolic-ref", "HEAD"]), MAIN);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_checkout_of_the_task_stays_and_says_why() {
    let stage = Stage::with_candidate();
    let inside = stage.task.join("old");
    let mut process = Command::new("/bin/sleep")
        .arg("60")
        .current_dir(&inside)
        .spawn()
        .unwrap();
    let boki = stage.open();
    let done = boki.deliver(stage.order("one"), vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, DELIVERED);
    let look = || async {
        boki.cleanup("checkout-1", &done.aim.candidate, NOW)
            .await
            .unwrap()
            .unwrap()
    };
    let left = look().await;
    assert_eq!(left.reasons, [Keep::InUse]);
    assert_eq!(left.candidate, done.aim.candidate);

    process.kill().unwrap();
    process.wait().unwrap();
    write(stage.task.join("later.txt"), "not accepted\n");
    assert_eq!(look().await.reasons, [Keep::NotInCandidate]);
    stage.commit(&stage.task, "later");
    assert_eq!(look().await.reasons, [Keep::NotInCandidate]);
    stage.git(&stage.task, &["reset", "-q", "--hard", "main"]);
    // Only the log of its `HEAD` still names that commit, until a branch does.
    assert_eq!(look().await.reasons, [Keep::TakenBack]);
    stage.git(&stage.task, &["branch", "rescued", "HEAD@{1}"]);
    assert_eq!(look().await.reasons, []);

    write(stage.project.join(".git/info/exclude"), ".env\n");
    write(stage.task.join(".env"), "secret\n");
    assert_eq!(look().await.reasons, [Keep::Ignored]);
    fs::remove_file(stage.task.join(".env")).unwrap();
    for mark in ["assume-unchanged", "skip-worktree"] {
        let set = ["update-index", &format!("--{mark}"), "a.txt"];
        stage.git(&stage.task, &set);
        write(stage.task.join("a.txt"), "hidden\n");
        assert_eq!(look().await.reasons, [Keep::Overlooked], "{mark}");
        let clear = ["update-index", &format!("--no-{mark}"), "a.txt"];
        stage.git(&stage.task, &clear);
        stage.git(&stage.task, &["checkout", "-q", "a.txt"]);
    }
    // A filter that the agent has set up. Git would run it to compare the file.
    let ran = stage.root.join("ran");
    for setting in ["clean", "process"] {
        let program = format!("touch '{}'; cat", ran.display());
        let set = ["config", &format!("filter.own.{setting}"), &program];
        stage.git(&stage.project, &set);
    }
    let required = ["config", "filter.own.required", "true"];
    stage.git(&stage.project, &required);
    write(
        stage.project.join(".git/info/attributes"),
        "a.txt filter=own\n",
    );
    touch(&stage.task.join("a.txt"));
    // Only the program could tell that this isn't a change.
    assert_eq!(look().await.reasons, [Keep::NotChecked]);
    assert!(!ran.exists());
    // A repository of its own, with settings of its own.
    let link = format!("160000,{},sub", done.aim.candidate);
    let add = ["update-index", "--add", "--cacheinfo", &link];
    stage.git(&stage.task, &add);
    stage.git(&stage.task, &["init", "-q", "sub"]);
    assert_eq!(look().await.reasons, [Keep::NotChecked]);

    // Still only a record, and the delivery is what it was.
    assert!(stage.task.join("a.txt").exists());
    assert_eq!(boki.of("acceptance-1").await.unwrap().deliveries, [done]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_receipt_without_an_identity_cannot_authorize_cleanup() {
    let stage = Stage::with_candidate();
    let boki = stage.open();
    boki.deliver(stage.order("one"), vec![], NOW).await.unwrap();
    let left = boki.left("checkout-1").await.unwrap().unwrap();
    let mut old = serde_json::to_value(&left).unwrap();
    old["format"] = json!(1);
    old["checkout"].as_object_mut().unwrap().remove("owner");
    stage
        .save(
            "boki.checkout_cleanup",
            "checkout-1",
            &old.to_string(),
            None,
        )
        .await;

    let left = boki
        .cleanup("checkout-1", &left.candidate, NOW)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(left.reasons, [Keep::NotAWorktree]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_receipt_that_could_not_be_saved_stops_the_delivery_before_the_write() {
    let stage = Stage::with_candidate();
    let base = stage.at_ref("main");
    let newer = json!({ "format": 3 }).to_string();
    stage
        .save("boki.checkout_cleanup", "checkout-1", &newer, None)
        .await;
    let boki = stage.open();
    let done = boki.deliver(stage.order("one"), vec![], NOW).await;
    assert!(matches!(done, Err(DeliveryError::NeedsNewerBoki)));
    assert_eq!(stage.at_ref("main"), base);
    assert_eq!(boki.unsettled().await.unwrap(), Default::default());
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_newer_boki_wrote_stays_and_keeps_its_branch() {
    let stage = Stage::with_candidate();
    let boki = stage.open();
    stage.around("before", r#"case "$*" in *read-tree*) exit 128;; esac"#);
    boki.deliver(stage.order("one"), vec![], NOW).await.unwrap();
    stage.calm();
    let body = json!({ "format": 3, "delivery": "unlike today" }).to_string();
    stage
        .save("boki.delivery", "one", &body, Some("acceptance-1"))
        .await;
    let garbled = "{ \"format\": 1 }";
    stage
        .save("boki.delivery", "zero", garbled, Some("acceptance-1"))
        .await;

    let again = boki.deliver(stage.order("one"), vec![], NOW).await;
    assert!(matches!(again, Err(DeliveryError::NeedsNewerBoki)));
    let done = boki.deliver(stage.order("two"), vec![], NOW).await.unwrap();
    assert_eq!(done.outcome, DELIVERED);
    let listed = boki.of("acceptance-1").await.unwrap();
    assert_eq!(listed.deliveries, [done]);
    assert_eq!(listed.newer, ["one"]);
    assert_eq!(listed.damaged, ["zero"]);
    let store = stage.store();
    let kept = store.load_row(&tenant(), "boki.delivery", "one").await;
    assert_eq!(kept.unwrap().unwrap().value, body);
}

#[tokio::test]
async fn an_order_that_git_could_read_as_something_else_is_refused() {
    let stage = Stage::with_candidate();
    let boki = stage.open();
    let zeros = "0".repeat(40);
    let changes: [&dyn Fn(&mut Aim); 6] = [
        &|aim| aim.target = "main".into(),
        &|aim| aim.target = "refs/tags/main".into(),
        &|aim| aim.target = "refs/heads/main\ncommit".into(),
        &|aim| aim.candidate = "task".into(),
        // It would create the branch.
        &|aim| aim.expected = zeros.clone(),
        &|aim| aim.root = "project".into(),
    ];
    for change in changes {
        let mut aim = stage.aim();
        change(&mut aim);
        let seen = boki.preview(aim).await;
        assert!(matches!(seen, Err(DeliveryError::Refused(_))), "{seen:?}");
    }
    assert_eq!(stage.writes(), [""; 0]);
}
