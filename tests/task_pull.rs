//! An accepted version goes to GitHub: its branch, the pull request and the merge, at the boundary of
//! the Host. GitHub is a stand-in with a real repository behind it. Nothing here reaches the network.
#![cfg(target_os = "macos")]

mod common;

use std::ops::Deref;
use std::time::{SystemTime, UNIX_EPOCH};

use boki_app::bridge::PersonalHostBridge;
use boki_app::managed::{Failed, Pending, PullWork, Words, Work, WorkAction};
use boki_app::tasks::{
    Agent, By, Gap, HostStep, Method, PullStatus, Reviews, Rules, Stage, Submission, TaskAction,
    TaskChange, TaskDone, TaskError,
};
use byok_store::SqliteStore;
use common::shop::{accept, check, command, commit, create, git, look, put, refused, write};
use serde_json::{Value, json};

/// In front of `git`: the address of GitHub is the repository of the stand-in.
const TO_HUB: &str = r#"case " $* " in *" push "*)
    env | sort >"$here/environment"
    printf '%s\n' "$*" >>"$here/pushed"
    export GIT_ALLOW_PROTOCOL=file
    set -- -c "url.file://HUB.insteadOf=https://github.com/sample/shop.git" "$@";; esac"#;

struct Shop(common::shop::Shop);

impl Deref for Shop {
    type Target = common::shop::Shop;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn rules() -> Rules {
    Rules {
        checks: vec![check("ok", "true")],
        pull_requests: vec!["main".into()],
        reviews: Some(Reviews::Waived {
            ground: "Only a test".into(),
        }),
        ..Rules::default()
    }
}

async fn set(
    host: &PersonalHostBridge,
    project: &str,
    revision: u64,
    rules: Rules,
) -> Result<TaskDone, TaskError> {
    let action = TaskAction::Rules {
        project: project.into(),
        revision,
        rules,
    };
    command(host, &format!("rules-{revision}"), action).await
}

impl Shop {
    async fn new() -> Self {
        let shop = common::shop::Shop::new().await;
        let hub = shop.code.hub();
        git(&shop.root, &["init", "-q", "--bare", hub.to_str().unwrap()]);
        git(&shop.repo, &["push", "-q", hub.to_str().unwrap(), "main"]);
        shop.stand_before_git();
        shop.around("before", &TO_HUB.replace("HUB", hub.to_str().unwrap()));
        Self(shop)
    }

    /// A task whose version the user has accepted.
    async fn accepted(&self, host: &PersonalHostBridge) -> (TaskDone, Work) {
        let project = self.project(host).await;
        set(host, &project, 0, rules()).await.unwrap();
        let task = create(host, &project, "Dates", Some("main"), &[]).await;
        let work = self.version(host, &task, "a.txt").await;
        (task, work)
    }

    async fn version(&self, host: &PersonalHostBridge, task: &TaskDone, file: &str) -> Work {
        let base = self.tip();
        let copy = self.root.join("elsewhere");
        let folder = copy.to_str().unwrap();
        git(
            &self.repo,
            &["worktree", "add", "-q", "--detach", folder, &base],
        );
        write(&copy.join(file), "new\n");
        let commit = commit(&copy, file);
        git(&self.repo, &["worktree", "remove", "--force", folder]);
        let work = look(host, task).await;
        let record = &work.basis.record;
        let submission = Submission {
            attempt: record.attempt(),
            replaces: record.candidates().next_back().map(|it| it.id.clone()),
            base: base.clone(),
            commit,
            told: record.revision(),
            implementers: vec![By::Agent(Agent {
                id: "boki".into(),
                run: "run-1".into(),
                model: None,
            })],
            limits: String::new(),
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let facts = work.basis.facts(Some(base), now.as_millis() as u64);
        let (request, step) = (format!("made-{file}"), HostStep::Submit(submission));
        let store = self.evidence();
        store.host(&request, step, &facts.unwrap()).await.unwrap();
        let made = look(host, task).await.verdict.candidate.unwrap();
        let work = common::shop::checked(host, task, &made).await;
        let action = accept(&work, &format!("accept-{file}"), None);
        press(host, task, action).await.unwrap()
    }

    fn at_hub(&self, branch: &str) -> Option<String> {
        let name = format!("refs/heads/{branch}");
        let refs = git(&self.code.hub(), &["show-ref"]);
        let line = refs
            .lines()
            .find(|line| line.ends_with(&format!(" {name}")));
        line.map(|line| line[..40].to_owned())
    }
}

async fn press(
    host: &PersonalHostBridge,
    task: &TaskDone,
    action: WorkAction,
) -> Result<Work, TaskError> {
    host.work(&task.id, action).await
}

fn commit_of(work: &Work) -> String {
    work.verdict.candidate.clone().unwrap().commit
}

fn open(work: &Work) -> WorkAction {
    let target = work.basis.task.brief.delivery.as_deref();
    WorkAction::OpenPull {
        candidate: work.verdict.candidate.clone().unwrap().id,
        shown: work.shown(),
        number: work
            .pull
            .as_ref()
            .and_then(|it| it.last.as_ref())
            .and_then(|it| {
                let seen = it.seen.as_ref()?;
                (seen.status == PullStatus::Open && Some(seen.base.as_str()) == target)
                    .then_some(seen.number)
            }),
        words: Words {
            title: " Fix the dates ".into(),
            body: "Only new files.\n\"quoted\"".into(),
        },
    }
}

fn merge(work: &Work) -> WorkAction {
    WorkAction::MergePull {
        candidate: work.verdict.candidate.clone().unwrap().id,
        shown: work.shown(),
        number: 7,
        method: Method::Squash,
    }
}

fn pull(work: &Work) -> &PullWork {
    work.pull.as_ref().unwrap()
}

fn gaps(work: &Work) -> Vec<Gap> {
    let last = pull(work).last.clone().unwrap();
    last.seen.unwrap().gaps
}

fn status(work: &Work) -> Option<PullStatus> {
    let last = pull(work).last.clone().unwrap();
    last.seen.map(|it| it.status)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_accepted_version_goes_into_a_pull_request_and_is_merged_there() {
    let shop = Shop::new().await;
    // What an agent can have set up in the project has no say in where it goes, or what runs.
    let other = shop.root.join("other.git");
    git(
        &shop.root,
        &["init", "-q", "--bare", other.to_str().unwrap()],
    );
    let instead = format!("url.file://{}.pushInsteadOf", other.display());
    git(&shop.repo, &["config", &instead, "https://github.com/"]);
    git(
        &shop.repo,
        &["config", "credential.helper", "!touch stolen"],
    );
    write(
        &shop.repo.join(".git/hooks/pre-push"),
        "#!/bin/sh\ntouch hooked\n",
    );
    let host = shop.open().await;
    let base = shop.tip();
    let (task, work) = shop.accepted(&host).await;
    assert!(pull(&work).may_open && !pull(&work).may_merge);
    // It isn't a gap that Boki may not merge into the local branch: the project wants it so.
    assert!(!work.handover.as_ref().unwrap().target_not_allowed);
    assert_eq!(shop.code.got("written"), "");

    let work = press(&host, &task, open(&work)).await.unwrap();
    let last = pull(&work).last.clone().unwrap();
    assert_eq!((last.pending, last.failed), (None, None));
    assert_eq!(status(&work), Some(PullStatus::Open));
    assert_eq!(gaps(&work), []);
    assert_eq!(work.verdict.stage, Stage::ToDeliver);
    assert_eq!(shop.at_hub(&last.branch), Some(commit_of(&work)));
    assert_eq!(shop.at_hub("main"), Some(base.clone()));
    let sent: Value = serde_json::from_str(&shop.code.got("sent")).unwrap();
    assert_eq!(
        sent,
        json!({
            "title": "Fix the dates", "body": "Only new files.\n\"quoted\"",
            "head": last.branch, "base": "main", "maintainer_can_modify": false,
        })
    );
    assert!(!last.branch.contains("ates"), "{}", last.branch);
    assert!(!shop.repo.join("hooked").exists() && !shop.repo.join("stolen").exists());
    assert_eq!(git(&other, &["count-objects"]), "0 objects, 0 kilobytes");

    // A `.netrc` of the user would come before the account of `gh`, which has their home again.
    let environment = std::fs::read_to_string(shop.root.join("environment")).unwrap();
    let is = |name: &str| {
        let mut lines = environment.lines();
        lines
            .find_map(|it| it.strip_prefix(&format!("{name}=")))
            .unwrap()
            .to_owned()
    };
    assert!(!is("HOME").is_empty() && is("HOME") != is("BOKI_GH_HOME"));
    assert_eq!(is("BOKI_GH"), shop.code.gh().to_str().unwrap());

    let work = press(&host, &task, merge(&work)).await.unwrap();
    assert_eq!(status(&work), Some(PullStatus::Merged));
    assert_eq!(work.verdict.stage, Stage::Finished);
    assert!(!work.handover.as_ref().unwrap().merging);
    let merged: Value = serde_json::from_str(&shop.code.got("merged")).unwrap();
    assert_eq!(
        merged,
        json!({"sha": commit_of(&work), "merge_method": "squash"})
    );
    // The local branch is the user's to bring up to date.
    assert_eq!(shop.tip(), base);
    // A page from before has nothing more to do.
    assert!(!pull(&work).may_open && !pull(&work).may_merge);
    refused(press(&host, &task, merge(&work)).await);
    assert_eq!(shop.code.got("written").lines().count(), 2);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_merged_while_github_names_anything_in_the_way() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (task, work) = shop.accepted(&host).await;
    let mut work = press(&host, &task, open(&work)).await.unwrap();
    let run = |name: &str, status: &str, conclusion: &str| json!({"__typename": "CheckRun", "name": name, "status": status, "conclusion": conclusion});
    let rollup = |count: usize, nodes: Vec<Value>| {
        json!({"contexts": {"totalCount": count, "nodes": nodes}}).to_string()
    };
    let failed = rollup(
        2,
        vec![
            run("a", "COMPLETED", "SUCCESS"),
            run("b", "COMPLETED", "FAILURE"),
        ],
    );
    let waits = rollup(1, vec![run("b", "IN_PROGRESS", "")]);
    let odd = rollup(1, vec![run("b", "COMPLETED", "SOMETHING_NEW")]);
    let many = rollup(101, vec![run("a", "COMPLETED", "SUCCESS")]);
    let names = || vec!["b".to_owned()];
    let cases = vec![
        (vec![("draft", "true")], vec![Gap::Draft]),
        (vec![("status", "DIRTY")], vec![Gap::Conflict]),
        (vec![("status", "BEHIND")], vec![Gap::Behind]),
        (vec![("status", "BLOCKED")], vec![Gap::Blocked]),
        (vec![("status", "UNKNOWN")], vec![Gap::Unknown]),
        (vec![("status", "UNSTABLE")], vec![Gap::Unknown]),
        (vec![("permission", "READ")], vec![Gap::NotAllowed]),
        (vec![("base", "next")], vec![Gap::OtherBase]),
        (
            vec![("status", "UNSTABLE"), ("checks", failed.as_str())],
            vec![Gap::ChecksFailed { names: names() }],
        ),
        // GitHub would let these go.
        (
            vec![("checks", failed.as_str())],
            vec![Gap::ChecksFailed { names: names() }],
        ),
        (
            vec![("checks", waits.as_str())],
            vec![Gap::ChecksPending { names: names() }],
        ),
        (
            vec![("checks", odd.as_str())],
            vec![Gap::ChecksFailed { names: names() }],
        ),
        (vec![("checks", many.as_str())], vec![Gap::Unknown]),
        (
            vec![("review", "\"CHANGES_REQUESTED\"")],
            vec![Gap::ChangesRequested],
        ),
        (
            vec![("status", "BLOCKED"), ("review", "\"REVIEW_REQUIRED\"")],
            vec![Gap::ReviewRequired],
        ),
        (
            vec![
                ("threads", r#"{"isResolved":false},{"isResolved":true}"#),
                ("thread-count", "2"),
            ],
            vec![Gap::Unresolved { count: 1 }],
        ),
        (vec![("thread-count", "1")], vec![Gap::Unknown]),
    ];
    for (says, wanted) in cases {
        for (what, says) in &says {
            shop.code.pull(what, Some(says));
        }
        // The page still shows that it could go.
        let pressed = press(&host, &task, merge(&work)).await;
        assert!(pressed.is_err(), "{says:?}");
        let now = look(&host, &task).await;
        assert_eq!(gaps(&now), wanted, "{says:?}");
        assert!(!pull(&now).may_merge, "{says:?}");
        for (what, _) in &says {
            shop.code.pull(what, None);
        }
        work = press(&host, &task, WorkAction::CheckPull).await.unwrap();
        assert!(pull(&work).may_merge, "{says:?}");
    }
    assert_eq!(shop.code.got("written").lines().count(), 1);

    // Somebody else has pushed to it.
    let branch = pull(&work).last.clone().unwrap().branch;
    git(
        &shop.code.hub(),
        &["update-ref", &format!("refs/heads/{branch}"), &shop.tip()],
    );
    assert!(press(&host, &task, merge(&work)).await.is_err());
    let now = look(&host, &task).await;
    assert_eq!(gaps(&now), [Gap::OtherHead]);
    assert_eq!(shop.code.got("written").lines().count(), 1);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_that_never_came_is_looked_up_and_nothing_is_done_twice() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (task, work) = shop.accepted(&host).await;
    // GitHub refuses the push.
    write(
        &shop.code.hub().join("hooks/pre-receive"),
        "#!/bin/sh\nexit 1\n",
    );
    let hook = shop.code.hub().join("hooks/pre-receive");
    let may_run = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&hook, may_run).unwrap();
    let work = press(&host, &task, open(&work)).await.unwrap();
    let last = pull(&work).last.clone().unwrap();
    assert_eq!((last.failed, last.pending), (Some(Failed::NotPushed), None));
    assert_eq!(shop.code.got("written"), "");
    std::fs::remove_file(&hook).unwrap();

    // It is there, and GitHub refuses the pull request.
    shop.code.pull("POST", Some("refused"));
    let work = press(&host, &task, open(&work)).await.unwrap();
    let last = pull(&work).last.clone().unwrap();
    assert_eq!(last.failed, Some(Failed::NotOpened));
    assert!(pull(&work).may_open);

    // It opens one, and the answer is lost. The version is not pushed again.
    shop.code.pull("POST", Some("lost"));
    let work = press(&host, &task, open(&work)).await.unwrap();
    assert_eq!(status(&work), Some(PullStatus::Open));
    assert_eq!(pull(&work).last.clone().unwrap().failed, None);
    let pushes = std::fs::read_to_string(shop.root.join("pushed")).unwrap();
    assert_eq!(pushes.lines().count(), 2);

    // A refusal is an answer. It is over once somebody has merged it by hand, see below.
    shop.code.pull("PUT", Some("refused"));
    let work = press(&host, &task, merge(&work)).await.unwrap();
    let last = pull(&work).last.clone().unwrap();
    assert_eq!((last.failed, last.pending), (Some(Failed::NotMerged), None));

    // GitHub fails while it merges, so nobody knows what came of it. Until then nothing else is done with the task.
    shop.code.pull("PUT", Some("broken"));
    let work = press(&host, &task, merge(&work)).await.unwrap();
    let last = pull(&work).last.clone().unwrap();
    assert!(matches!(last.pending, Some(Pending::Merge { .. })));
    assert!(!pull(&work).may_merge && !pull(&work).may_open);
    assert!(!work.handover.as_ref().unwrap().merging);
    refused(press(&host, &task, merge(&work)).await);
    refused(press(&host, &task, open(&work)).await);
    let cancel = TaskAction::Change {
        task: task.id.clone(),
        revision: task.revision,
        change: TaskChange::Cancel,
    };
    refused(command(&host, "cancel", cancel).await);
    assert_eq!(
        shop.code
            .got("written")
            .lines()
            .filter(|it| it.starts_with("PUT"))
            .count(),
        2
    );

    // It was merged all the same, and another Boki finds that out.
    host.shutdown().await;
    drop(host);
    let host = shop.open().await;
    shop.code.pull("head", Some(&commit_of(&work)));
    shop.code.pull("state", Some("MERGED"));
    // Not to wait any longer says nothing about the merge, and the target can be gone by now.
    let work = press(&host, &task, WorkAction::GiveUpPull).await.unwrap();
    assert_eq!(work.verdict.stage, Stage::ToDeliver);
    shop.code.has_branch("main", false);
    let work = press(&host, &task, WorkAction::CheckPull).await.unwrap();
    assert_eq!(work.verdict.stage, Stage::Finished);
    assert_eq!(pull(&work).last.clone().unwrap().failed, None);
    assert_eq!(
        shop.code
            .got("written")
            .lines()
            .filter(|it| it.starts_with("PUT"))
            .count(),
        2
    );
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_what_the_project_allows_and_only_a_branch_of_boki_is_written() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (task, work) = shop.accepted(&host).await;
    let project = work.basis.project.id.clone();
    let both = Rules {
        local_delivery: vec!["main".into()],
        ..rules()
    };
    refused(set(&host, &project, 1, both).await);

    // Somebody has a branch of that name.
    let branch = format!("boki/{}", &task.id["task-".len()..][..12]);
    let theirs = shop.tip();
    git(
        &shop.code.hub(),
        &["update-ref", &format!("refs/heads/{branch}"), &theirs],
    );
    refused(press(&host, &task, open(&work)).await);
    assert_eq!(shop.at_hub(&branch), Some(theirs));
    git(
        &shop.code.hub(),
        &["update-ref", "-d", &format!("refs/heads/{branch}")],
    );

    // A page from before the last change of the rules.
    let none = Rules {
        pull_requests: vec![],
        ..rules()
    };
    set(&host, &project, 1, none).await.unwrap();
    let stale = press(&host, &task, open(&work)).await;
    assert!(matches!(stale, Err(TaskError::Stale)), "{stale:?}");
    let work = look(&host, &task).await;
    assert_eq!(work.pull, None);
    refused(press(&host, &task, open(&work)).await);

    // Another account.
    set(&host, &project, 2, rules()).await.unwrap();
    let work = look(&host, &task).await;
    shop.code.state("account-b");
    assert!(press(&host, &task, open(&work)).await.is_err());
    shop.code.state("ok");
    assert_eq!(
        (shop.at_hub(&branch), &*shop.code.got("written")),
        (None, "")
    );
    assert!(!shop.root.join("pushed").exists());
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_version_takes_the_place_of_the_old_one_in_the_same_pull_request() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (task, work) = shop.accepted(&host).await;
    let first = press(&host, &task, open(&work)).await.unwrap();
    common::shop::send_back(&host, &task, "back", "Not yet").await;
    let work = shop.version(&host, &task, "b.txt").await;
    assert_ne!(commit_of(&work), commit_of(&first));
    assert!(pull(&work).may_open && !pull(&work).may_merge);
    let work = press(&host, &task, open(&work)).await.unwrap();
    let last = pull(&work).last.clone().unwrap();
    assert_eq!(shop.at_hub(&last.branch), Some(commit_of(&work)));
    assert_eq!(last.seen.unwrap().number, 7);
    assert!(pull(&work).may_merge);
    assert_eq!(shop.code.got("written").lines().count(), 1);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_row_of_another_boki_stops_the_task_and_stays_as_it_is() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (task, work) = shop.accepted(&host).await;
    let file = shop.root.join("state/host/byok.sqlite");
    let store = SqliteStore::open(&file).unwrap();
    let theirs = json!({"format": 2, "something": "new"});
    put(&store, "boki.pull_request", &task.id, &theirs, &[]).await;
    let now = look(&host, &task).await;
    assert!(pull(&now).unreadable && !pull(&now).may_open);
    assert!(press(&host, &task, open(&work)).await.is_err());
    assert_eq!(shop.code.got("written"), "");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commits_that_only_this_computer_has_are_not_published_with_a_version() {
    let shop = Shop::new().await;
    write(&shop.repo.join("private.txt"), "private\n");
    commit(&shop.repo, "never pushed");
    let host = shop.open().await;
    let (task, work) = shop.accepted(&host).await;
    refused(press(&host, &task, open(&work)).await);
    assert!(!shop.root.join("pushed").exists());

    // Now they are the user's own to publish.
    git(
        &shop.repo,
        &["push", "-q", shop.code.hub().to_str().unwrap(), "main"],
    );
    shop.code.set_sha(&shop.tip());
    let work = press(&host, &task, open(&work)).await.unwrap();
    assert!(pull(&work).may_merge);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_update_never_opens_another_pull_request() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (task, work) = shop.accepted(&host).await;
    let first = press(&host, &task, open(&work)).await.unwrap();
    let branch = pull(&first).last.clone().unwrap().branch;
    common::shop::send_back(&host, &task, "back", "Not yet").await;
    let work = shop.version(&host, &task, "b.txt").await;

    // Someone changed the target of the open pull request on GitHub.
    shop.code.pull("base", Some("next"));
    let elsewhere =
        "The pull request of this task goes into another branch. Close it on GitHub first.";
    assert_eq!(refused(press(&host, &task, open(&work)).await), elsewhere);
    let seen_elsewhere = look(&host, &task).await;
    assert_eq!(
        seen_elsewhere
            .pull
            .as_ref()
            .and_then(|it| it.last.as_ref()?.seen.as_ref())
            .map(|it| it.base.as_str()),
        Some("next")
    );
    assert_eq!(
        refused(press(&host, &task, open(&seen_elsewhere)).await),
        elsewhere
    );
    assert_eq!(shop.at_hub(&branch), Some(commit_of(&first)));
    assert_eq!(shop.code.got("written").lines().count(), 1);
    shop.code.pull("base", None);

    shop.code.pull("state", Some("CLOSED"));
    let stale = press(&host, &task, open(&work)).await;
    assert!(matches!(stale, Err(TaskError::Stale)), "{stale:?}");
    assert_eq!(shop.code.got("written").lines().count(), 1);

    // The page shows that, and what it offers now is a new one.
    let work = look(&host, &task).await;
    assert_eq!(status(&work), Some(PullStatus::Closed));
    let work = press(&host, &task, open(&work)).await.unwrap();
    assert_eq!(status(&work), Some(PullStatus::Open));
    assert_eq!(shop.code.got("written").lines().count(), 2);

    // An update that doesn't arrive leaves the earlier version there.
    common::shop::send_back(&host, &task, "back-2", "Not yet").await;
    let work = shop.version(&host, &task, "c.txt").await;
    let hook = shop.code.hub().join("hooks/pre-receive");
    write(&hook, "#!/bin/sh\nexit 1\n");
    let may_run = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&hook, may_run).unwrap();
    let work = press(&host, &task, open(&work)).await.unwrap();
    let last = pull(&work).last.clone().unwrap();
    assert_eq!(last.failed, Some(Failed::NotPushed));
    assert_eq!(last.placed, last.seen.map(|it| it.head));
    assert!(pull(&work).may_open && !pull(&work).may_merge);
    host.shutdown().await;
}
