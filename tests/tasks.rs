//! The Host's task boundary with isolated hc and GitHub providers.
#![cfg(target_os = "macos")]

mod common;
use common::code::CodeFixture;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use boki_app::bridge::{PersonalHostBridge, PersonalHostConfig, RuntimeSource};
use boki_app::tasks::{
    Brief, CoreSocket, DependencyError, GitHubNumber, GitHubType, Source, TaskAction, TaskChange,
    TaskCommand, TaskDone, TaskError, TaskQuery, TaskState, TaskStore, TaskTotals, TaskView,
};
use byok_kernel::TenantId;
use byok_remote::{
    PhoneInbound, RemoteEndpoint, connect_managed, generate_phone_keypair, now_unix_ms,
    pair_with_host,
};
use byok_store::SqliteStore;
use byok_store::runs::{RowChange, RunStore as _, write_rows};
use byok_wire::direct_channel::QrPayload;
use common::host::open_real_host;
use serde_json::{Value, json};
use tempfile::TempDir;

struct Home {
    code: CodeFixture,
    _tmp: TempDir,
    root: PathBuf,
}

impl Home {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        Self {
            _tmp: tmp,
            root,
            code: CodeFixture::new(),
        }
    }

    fn tenant() -> TenantId {
        TenantId::new("tenant-boki").unwrap()
    }

    fn open(&self) -> PersonalHostBridge {
        let config =
            PersonalHostConfig::new(self.root.join("data"), "boki-desktop", Self::tenant())
                .with_runtime_source(RuntimeSource::Disabled)
                .with_code_socket(self.code.socket())
                .with_github_cli(self.code.gh());
        open_real_host(config)
    }

    fn repository(&self, name: &str) -> PathBuf {
        let folder = self.root.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        git(&folder, &["init", "-q"]);
        self.code.connect(&folder, "sample/shop");
        folder
    }
}

fn git(folder: &Path, arguments: &[&str]) {
    let done = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(arguments)
        .current_dir(folder)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(done.success(), "git {arguments:?}");
}

fn command(request: impl Into<String>, action: TaskAction) -> TaskCommand {
    TaskCommand {
        request: request.into(),
        action,
    }
}

fn register(folder: &Path) -> TaskAction {
    TaskAction::Register {
        folder: folder.to_str().unwrap().into(),
        target: None,
    }
}

fn brief(title: &str) -> Brief {
    Brief {
        title: title.into(),
        ..Brief::default()
    }
}

fn create(project: &str, title: &str) -> TaskAction {
    TaskAction::Create {
        project: project.into(),
        brief: brief(title),
        source: None,
        parent: None,
    }
}

fn change(task: &TaskDone, change: TaskChange) -> TaskAction {
    TaskAction::Change {
        task: task.id.clone(),
        revision: task.revision,
        change,
    }
}

fn depend(on: &[&TaskDone]) -> TaskChange {
    TaskChange::Depend {
        on: on.iter().map(|task| task.id.clone()).collect(),
    }
}

fn from_message(project: &TaskDone, title: &str, message: &str) -> TaskAction {
    TaskAction::Create {
        project: project.id.clone(),
        brief: brief(title),
        source: Some(Source::Message {
            thread: "thread-main".into(),
            message: message.into(),
        }),
        parent: None,
    }
}

/// Each action under a request of its own.
async fn run(host: &PersonalHostBridge, action: TaskAction) -> Result<TaskDone, TaskError> {
    let mut id = [0u8; 8];
    getrandom::fill(&mut id).unwrap();
    let request = format!("request-{}", u64::from_le_bytes(id));
    host.task_command(command(request, action)).await
}

async fn all(host: &PersonalHostBridge) -> TaskView {
    let query = TaskQuery {
        limit: 100,
        ..TaskQuery::default()
    };
    host.tasks(query).await.unwrap()
}

fn titles(view: &TaskView) -> Vec<&str> {
    view.tasks
        .iter()
        .map(|task| task.brief.title.as_str())
        .collect()
}

#[tokio::test]
async fn a_task_outlives_the_host_and_a_repeated_request_changes_nothing() {
    let home = Home::new();
    let host = home.open();
    let project = run(&host, register(&home.repository("shop")))
        .await
        .unwrap();
    let written = Brief {
        title: "Export to Excel".into(),
        goal: "Old versions open it too".into(),
        criteria: vec!["The export test passes".into()],
        delivery: Some("main".into()),
    };
    let make = command(
        "make",
        TaskAction::Create {
            project: project.id.clone(),
            brief: written.clone(),
            source: None,
            parent: None,
        },
    );
    let made = host.task_command(make.clone()).await.unwrap();
    assert!(made.created);
    let edit = command("edit", change(&made, TaskChange::Edit(brief("Export"))));
    let edited = host.task_command(edit.clone()).await.unwrap();
    let pause = TaskChange::Pause {
        reason: "Waiting for the customer".into(),
    };
    run(&host, change(&edited, pause)).await.unwrap();
    let before = all(&host).await;
    host.shutdown().await;
    drop(host);

    let host = home.open();
    assert_eq!(all(&host).await, before);
    assert_eq!(before.tasks.len(), 1);
    assert_eq!(before.tasks[0].state, TaskState::Paused);
    assert_eq!(before.tasks[0].pause_reason, "Waiting for the customer");
    // Both were answered before the restart, and the task has moved on since.
    assert_eq!(host.task_command(make).await.unwrap(), made);
    assert_eq!(host.task_command(edit).await.unwrap(), edited);
    let other = host
        .task_command(command("make", create(&project.id, "Something else")))
        .await;
    assert!(matches!(other, Err(TaskError::RequestReused)), "{other:?}");
    assert_eq!(all(&host).await, before);
}

#[tokio::test]
async fn a_repository_is_one_project_and_a_clone_another() {
    let home = Home::new();
    let host = home.open();
    let shop = home.repository("one/shop");
    git(&shop, &["commit", "-q", "--allow-empty", "-m", "first"]);
    git(&shop, &["worktree", "add", "-q", "../shop-export"]);
    std::fs::create_dir(shop.join("src")).unwrap();
    std::fs::create_dir(home.root.join("two")).unwrap();
    git(&home.root.join("two"), &["clone", "-q", "../one/shop"]);

    let copy = home.root.join("one/shop-export");
    let first = run(&host, register(&copy)).await.unwrap();
    for same in [&shop, &shop.join("src")] {
        let again = run(&host, register(same)).await.unwrap();
        assert_eq!((again.id, again.created), (first.id.clone(), false));
    }
    let clone = home.root.join("two/shop");
    home.code.connect(&clone, "sample/shop");
    let second = run(&host, register(&clone)).await.unwrap();
    assert!(second.created);
    let view = all(&host).await;
    let roots: Vec<_> = view.projects.iter().map(|p| Path::new(&p.root)).collect();
    assert_eq!(roots, [&shop, &clone]);

    let occupied = host
        .preview_project(clone.to_str().unwrap(), Some("origin"), None)
        .await
        .unwrap();
    let moved = run(
        &host,
        TaskAction::Rebind {
            project: first.id.clone(),
            revision: first.revision,
            confirmed: occupied,
        },
    )
    .await;
    assert!(
        matches!(moved, Err(TaskError::BindingChanged)),
        "must not return the other project's receipt: {moved:?}"
    );
    assert_eq!(all(&host).await.projects, view.projects);

    // The same message for both. Within a project it makes one task.
    let here = run(&host, from_message(&first, "Here", "m7")).await;
    let there = run(&host, from_message(&second, "There", "m7")).await;
    let here = here.unwrap();
    assert_ne!(here.id, there.unwrap().id);
    let again = run(&host, from_message(&first, "Here again", "m7")).await;
    let again = again.unwrap();
    assert_eq!((again.id, again.created), (here.id, false));
    assert_eq!(titles(&all(&host).await), ["Here", "There"]);
    let only = TaskQuery {
        project: Some(second.id),
        limit: 100,
        ..TaskQuery::default()
    };
    assert_eq!(titles(&host.tasks(only).await.unwrap()), ["There"]);

    // Without the file that names its repository a worktree belongs to none.
    std::fs::remove_file(shop.join(".git/worktrees/shop-export/commondir")).unwrap();
    let lost = run(&host, register(&copy)).await;
    assert!(matches!(lost, Err(TaskError::NoRepository)), "{lost:?}");
    std::fs::create_dir(home.root.join("notes")).unwrap();
    let none = run(&host, register(&home.root.join("notes"))).await;
    assert!(matches!(none, Err(TaskError::NoRepository)), "{none:?}");
}

#[tokio::test]
async fn the_root_of_a_project_is_a_work_tree() {
    let home = Home::new();
    let host = home.open();
    let part = home.repository("part");
    git(&part, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let app = home.repository("app");
    let from = part.to_str().unwrap();
    let allow = "protocol.file.allow=always";
    let add = [
        "-c",
        allow,
        "submodule",
        "--quiet",
        "add",
        from,
        "a #1 part",
    ];
    git(&app, &add);
    let module = app.join("a #1 part");
    home.code.connect(&module, "sample/part");
    git(&module, &["worktree", "add", "-q", "../../module-copy"]);
    let store = home.root.join("store");
    let apart = home.root.join("apart");
    std::fs::create_dir(&apart).unwrap();
    let separate = format!("--separate-git-dir={}", store.display());
    git(&apart, &["init", "-q", &separate]);
    home.code.connect(&apart, "sample/apart");
    git(&apart, &["commit", "-q", "--allow-empty", "-m", "first"]);
    git(&apart, &["worktree", "add", "-q", "../apart-copy"]);
    let bare = home.root.join("bare");
    std::fs::create_dir(&bare).unwrap();
    git(&bare, &["clone", "-q", "--bare", from, ".git"]);
    git(&bare, &["worktree", "add", "-q", "../bare-copy"]);

    // Git writes down where a submodule is, and nothing about the other two.
    let copy = home.root.join("module-copy");
    let known = run(&host, register(&copy)).await.unwrap();
    for untold in ["apart-copy", "bare-copy", "bare"] {
        let refused = run(&host, register(&home.root.join(untold))).await;
        assert!(
            matches!(refused, Err(TaskError::NoMainFolder)),
            "{untold}: {refused:?}"
        );
    }
    assert_eq!(run(&host, register(&module)).await.unwrap().id, known.id);
    run(&host, register(&apart)).await.unwrap();
    let view = all(&host).await;
    let roots: Vec<_> = view.projects.iter().map(|p| Path::new(&p.root)).collect();
    assert_eq!(roots, [&module, &apart]);
}

#[tokio::test]
async fn a_new_task_goes_last_whatever_the_clock_says() {
    let home = Home::new();
    let folder = home.repository("shop");
    let file = home.root.join("tasks.sqlite");
    let open = || {
        let store = SqliteStore::open(&file).unwrap();
        TaskStore::new_with_socket(
            Arc::new(store),
            Home::tenant(),
            Some(home.code.socket().into()),
            home.code.gh(),
        )
    };
    let shown = async |tasks: &TaskStore| {
        let query = TaskQuery {
            limit: 100,
            ..TaskQuery::default()
        };
        let view = tasks.view(query).await.unwrap();
        titles(&view).concat()
    };
    let tasks = open();
    let project = tasks.command(command("shop", register(&folder)), 1_000);
    let project = project.await.unwrap().id;
    let make = |title: &str| command(title, create(&project, title));
    let a = tasks.command(make("a"), 1_000).await.unwrap();
    let b = tasks.command(make("b"), 1_000).await.unwrap();
    let to_the_end = TaskChange::Move { after: Some(b.id) };
    let moved = command("move", change(&a, to_the_end));
    tasks.command(moved, 1_000).await.unwrap();
    tasks.command(make("c"), 1_000).await.unwrap();
    assert_eq!(shown(&tasks).await, "bac");
    drop(tasks);

    let tasks = open();
    tasks.command(make("d"), 10).await.unwrap();
    assert_eq!(shown(&tasks).await, "bacd");
}

#[tokio::test]
async fn github_links_use_the_confirmed_repository_and_the_objects_stable_id() {
    let home = Home::new();
    let host = home.open();
    let first = run(&host, register(&home.repository("one"))).await.unwrap();
    let other = home.repository("two");
    home.code.connect(&other, "sample/second");
    let second = run(&host, register(&other)).await.unwrap();
    let link = |project: &TaskDone, number, title| TaskAction::Create {
        project: project.id.clone(),
        brief: brief(title),
        source: Some(Source::GitHub(GitHubNumber { number })),
        parent: None,
    };

    let issue = run(&host, link(&first, 11, "First issue")).await.unwrap();
    run(&host, link(&second, 11, "Same number")).await.unwrap();
    run(&host, link(&first, 12, "Review changes"))
        .await
        .unwrap();
    assert!(matches!(
        run(&host, link(&first, 13, "Transferred")).await,
        Err(TaskError::BindingChanged)
    ));
    assert!(matches!(
        run(&host, link(&first, 14, "Missing")).await,
        Err(TaskError::Refused(_))
    ));
    host.shutdown().await;
    drop(host);

    let host = home.open();
    let duplicate = run(&host, link(&first, 11, "Another goal")).await.unwrap();
    assert_eq!((duplicate.id, duplicate.created), (issue.id, false));
    let view = all(&host).await;
    assert_eq!(view.tasks.len(), 3);
    for (title, repo, number, kind) in [
        ("First issue", 42, 11, GitHubType::Issue),
        ("Same number", 43, 11, GitHubType::Issue),
        ("Review changes", 42, 12, GitHubType::PullRequest),
    ] {
        let task = view
            .tasks
            .iter()
            .find(|task| task.brief.title == title)
            .unwrap();
        let Some(Source::GitHub(object)) = &task.source else {
            panic!("lost GitHub source");
        };
        assert_eq!(object.host, "github.com");
        assert_eq!(object.repository_id, repo);
        assert_eq!(object.number, number);
        assert_eq!(object.object_type, kind);
        assert_eq!(object.node_id, format!("node-{repo}-{number}"));
        assert_eq!(task.state, TaskState::Todo);
        assert!(!view.phases.contains_key(&task.id));
    }
    host.shutdown().await;
}

#[tokio::test]
async fn a_cancelled_task_gives_its_source_back() {
    let home = Home::new();
    let host = home.open();
    let project = run(&host, register(&home.repository("shop")))
        .await
        .unwrap();
    let old = run(&host, from_message(&project, "Old", "m1")).await;
    let old = old.unwrap();
    run(&host, change(&old, TaskChange::Cancel)).await.unwrap();
    let new = run(&host, from_message(&project, "New", "m1")).await;
    let new = new.unwrap();
    assert!(new.created);
    assert_ne!(new.id, old.id);
    let again = run(&host, from_message(&project, "Third", "m1")).await;
    let again = again.unwrap();
    assert_eq!((again.id, again.created), (new.id, false));
    assert_eq!(titles(&all(&host).await), ["Old", "New"]);

    for unusable in [String::new(), "m".repeat(257)] {
        let refused = run(&host, from_message(&project, "None", &unusable)).await;
        assert!(matches!(refused, Err(TaskError::Refused(_))), "{refused:?}");
    }
}

#[tokio::test]
async fn totals_count_every_task_and_the_pages_show_each_one_once() {
    let home = Home::new();
    let host = home.open();
    let project = run(&host, register(&home.repository("shop")))
        .await
        .unwrap();
    // More than one page of the store has.
    for n in 0..300 {
        let task = run(&host, create(&project.id, &format!("{n:03}")))
            .await
            .unwrap();
        let next = match n % 10 {
            0 => TaskChange::Cancel,
            1 | 2 => TaskChange::Pause {
                reason: String::new(),
            },
            _ => continue,
        };
        run(&host, change(&task, next)).await.unwrap();
    }
    let totals = TaskTotals {
        todo: 210,
        working: 0,
        review: 0,
        paused: 60,
        cancelled: 30,
        done: 0,
    };
    let mut query = TaskQuery {
        state: Some(TaskState::Todo),
        limit: 50,
        ..TaskQuery::default()
    };
    let mut seen = Vec::new();
    loop {
        let page = host.tasks(query.clone()).await.unwrap();
        assert_eq!(page.totals, totals);
        seen.extend(titles(&page).into_iter().map(str::to_owned));
        query.after = page.next;
        if query.after.is_none() {
            break;
        }
    }
    let todo = (0..300).filter(|n| n % 10 > 2);
    assert_eq!(seen, todo.map(|n| format!("{n:03}")).collect::<Vec<_>>());
}

#[tokio::test]
async fn what_a_newer_boki_wrote_stays_as_it_is_and_hides_nothing_else() {
    let home = Home::new();
    let host = home.open();
    let project = run(&host, register(&home.repository("shop")))
        .await
        .unwrap();
    let newer = run(&host, create(&project.id, "Newer")).await.unwrap();
    let mine = run(&host, create(&project.id, "Mine")).await.unwrap();
    host.shutdown().await;
    drop(host);

    let area = "boki.task";
    let file = home.root.join("data/host/byok.sqlite");
    let store = SqliteStore::open(&file).unwrap();
    let tenant = Home::tenant();
    let row = store.load_row(&tenant, area, &newer.id).await.unwrap();
    let places = |index: &str, group: &str| byok_store::runs::Place {
        index: index.into(),
        group: group.into(),
        at: 1,
    };
    let body = json!({ "format": 3, "state": "running" }).to_string();
    let change_of = RowChange {
        area: area.into(),
        key: newer.id.clone(),
        expected: Some(row.unwrap().revision),
        body: body.clone(),
        places: vec![places("all", ""), places("project", &project.id)],
        wake: None,
    };
    write_rows(&store, &tenant, vec![], vec![change_of])
        .await
        .unwrap();
    let newer = TaskDone {
        revision: newer.revision + 1,
        ..newer
    };

    let host = home.open();
    let view = all(&host).await;
    assert_eq!(titles(&view), ["Mine"]);
    assert_eq!(view.newer_tasks, [newer.id.as_str()]);
    for refused in [
        change(&newer, TaskChange::Edit(brief("Over it"))),
        change(&mine, depend(&[&newer])),
    ] {
        let refused = run(&host, refused).await;
        assert!(
            matches!(refused, Err(TaskError::NeedsNewerBoki)),
            "{refused:?}"
        );
    }
    let edit = TaskChange::Edit(brief("Still mine"));
    let mine = run(&host, change(&mine, edit)).await.unwrap();
    // To the end and back to the front, so past the newer one at least once.
    let last = run(&host, create(&project.id, "Last")).await.unwrap();
    let to_the_end = TaskChange::Move {
        after: Some(last.id),
    };
    let mine = run(&host, change(&mine, to_the_end)).await.unwrap();
    assert_eq!(titles(&all(&host).await), ["Last", "Still mine"]);
    run(&host, change(&mine, TaskChange::Move { after: None }))
        .await
        .unwrap();
    let kept = store.load_row(&tenant, area, &newer.id).await.unwrap();
    let kept = kept.unwrap();
    assert_eq!((kept.revision, kept.value), (newer.revision, body));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_changes_at_the_same_time_one_wins() {
    let home = Home::new();
    let host = Arc::new(home.open());
    let send = |commands: Vec<TaskCommand>| {
        let host = Arc::clone(&host);
        async move {
            let mut running = tokio::task::JoinSet::new();
            for command in commands {
                let host = Arc::clone(&host);
                running.spawn(async move { host.task_command(command).await });
            }
            running.join_all().await
        }
    };

    // Each under a request of its own, for the same repository and then for the same message.
    let shop = home.repository("shop");
    let several = |action: TaskAction, name: &str| {
        let commands = (0..8).map(|n| command(format!("{name}-{n}"), action.clone()));
        commands.collect::<Vec<_>>()
    };
    let made_once = |done: Vec<Result<TaskDone, TaskError>>| {
        let done: Vec<_> = done.into_iter().map(Result::unwrap).collect();
        assert_eq!(done.iter().filter(|done| done.created).count(), 1);
        assert!(done.iter().all(|other| other.id == done[0].id), "{done:?}");
        done[0].clone()
    };
    let project = made_once(send(several(register(&shop), "register")).await);
    let from = from_message(&project, "Export", "m1");
    let task = made_once(send(several(from, "create")).await);
    let view = all(&host).await;
    assert_eq!((view.projects.len(), view.tasks.len()), (1, 1));

    let edit = |n: usize| change(&task, TaskChange::Edit(brief(&format!("Edit {n}"))));
    let edits = (0..8).map(|n| command(format!("edit-{n}"), edit(n)));
    let done = send(edits.collect()).await;
    assert_eq!(done.iter().filter(|done| done.is_ok()).count(), 1);
    let lost = done.iter().filter(|d| matches!(d, Err(TaskError::Stale)));
    assert_eq!(lost.count(), 7, "{done:?}");
    let now = done.into_iter().find_map(Result::ok).unwrap();
    assert_eq!(all(&host).await.tasks[0].revision, now.revision);

    // One press that arrives several times is one change.
    let pause = TaskChange::Pause {
        reason: String::new(),
    };
    let press = command("press", change(&now, pause));
    for done in send(vec![press; 8]).await {
        assert_eq!(done.unwrap().revision, now.revision + 1);
    }

    // Each closes half of a circle that neither can see alone.
    for round in 0..10 {
        let left = run(&host, create(&project.id, "Left")).await.unwrap();
        let right = run(&host, create(&project.id, "Right")).await.unwrap();
        let halves = vec![
            command(format!("l{round}"), change(&left, depend(&[&right]))),
            command(format!("r{round}"), change(&right, depend(&[&left]))),
        ];
        let done = send(halves).await;
        assert_eq!(done.iter().filter(|d| d.is_ok()).count(), 1, "{done:?}");
        let circle = done.iter().any(|d| matches!(d, Err(TaskError::Circle)));
        assert!(circle, "{done:?}");
    }

    // The copy of the data that an update makes has all of a task or nothing.
    let _updating = host.pause_for_update().await;
    let late = run(&host, create(&project.id, "Late")).await;
    assert!(matches!(late, Err(TaskError::Updating)), "{late:?}");
}

#[tokio::test]
async fn tasks_belong_together_only_within_a_project_and_never_in_a_circle() {
    let home = Home::new();
    let host = home.open();
    let shop = run(&host, register(&home.repository("shop")))
        .await
        .unwrap();
    let blog = run(&host, register(&home.repository("blog")))
        .await
        .unwrap();
    let one = run(&host, create(&shop.id, "One")).await.unwrap();
    let two = run(&host, create(&shop.id, "Two")).await.unwrap();
    let three = run(&host, create(&shop.id, "Three")).await.unwrap();
    let post = run(&host, create(&blog.id, "Post")).await.unwrap();

    let two = run(&host, change(&two, depend(&[&one]))).await.unwrap();
    let three = run(&host, change(&three, depend(&[&two]))).await.unwrap();
    let circle = run(&host, change(&one, depend(&[&three]))).await;
    assert!(matches!(circle, Err(TaskError::Circle)), "{circle:?}");

    let part = |project: &str, parent: &str| TaskAction::Create {
        project: project.into(),
        brief: brief("Part"),
        source: None,
        parent: Some(parent.into()),
    };
    let other = run(&host, change(&one, depend(&[&post]))).await;
    assert!(matches!(other, Err(TaskError::OtherProject)), "{other:?}");
    let other = run(&host, part(&blog.id, &one.id)).await;
    assert!(matches!(other, Err(TaskError::OtherProject)), "{other:?}");
    let unknown = run(&host, part(&shop.id, "task-unknown")).await;
    assert!(matches!(unknown, Err(TaskError::NoTask)), "{unknown:?}");
    let unknown = run(&host, create("project-unknown", "Lost")).await;
    assert!(matches!(unknown, Err(TaskError::NoProject)), "{unknown:?}");

    let view = all(&host).await;
    assert_eq!(titles(&view), ["One", "Two", "Three", "Post"]);
    assert_eq!(view.tasks[0].dependencies, BTreeSet::new());
    let part = run(&host, part(&shop.id, &one.id)).await.unwrap();
    let view = all(&host).await;
    let part = view.tasks.iter().find(|task| task.id == part.id).unwrap();
    assert_eq!(part.parent.as_deref(), Some(one.id.as_str()));
}

#[tokio::test]
async fn a_task_goes_where_the_user_puts_it() {
    let home = Home::new();
    let host = home.open();
    let project = run(&host, register(&home.repository("shop")))
        .await
        .unwrap();
    for title in ["a", "b", "c"] {
        run(&host, create(&project.id, title)).await.unwrap();
    }
    let put = async |title: &str, after: Option<&str>| {
        let view = all(&host).await;
        let find = |title: &str| view.tasks.iter().find(|t| t.brief.title == title).unwrap();
        let action = TaskAction::Change {
            task: find(title).id.clone(),
            revision: find(title).revision,
            change: TaskChange::Move {
                after: after.map(|after| find(after).id.clone()),
            },
        };
        run(&host, action).await.unwrap();
        titles(&all(&host).await).concat()
    };
    assert_eq!(put("c", None).await, "cab");
    assert_eq!(put("c", Some("b")).await, "abc");
    // Often enough that the numbers between two tasks run out.
    for _ in 0..40 {
        assert_eq!(put("c", Some("a")).await, "acb");
        assert_eq!(put("b", Some("a")).await, "abc");
    }
}

#[tokio::test]
async fn a_cancelled_task_stays_cancelled() {
    let home = Home::new();
    let host = home.open();
    let project = run(&host, register(&home.repository("shop")))
        .await
        .unwrap();
    let task = run(&host, create(&project.id, "Export")).await.unwrap();
    let pause = TaskChange::Pause {
        reason: "Later".into(),
    };
    let task = run(&host, change(&task, pause)).await.unwrap();
    let task = run(&host, change(&task, TaskChange::Resume)).await.unwrap();
    let now = all(&host).await.tasks.remove(0);
    assert_eq!((now.state, now.pause_reason), (TaskState::Todo, "".into()));
    let task = run(&host, change(&task, TaskChange::Cancel)).await.unwrap();
    for refused in [TaskChange::Resume, TaskChange::Edit(brief("Again"))] {
        let refused = run(&host, change(&task, refused)).await;
        assert!(matches!(refused, Err(TaskError::Refused(_))), "{refused:?}");
    }
    assert_eq!(all(&host).await.tasks[0].state, TaskState::Cancelled);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_hears_nothing_about_tasks() {
    let home = Home::new();
    let host = home.open();
    host.bootstrap_host().await.unwrap();
    let address = host.enable_remote().await.unwrap();
    let pairing = host.start_pairing("https://boki.example").unwrap();
    let qr = QrPayload::decode(&pairing.qr_uri).unwrap();
    let endpoint = RemoteEndpoint::LoopbackWs {
        port: address.port(),
    };
    let (_, keys) = generate_phone_keypair();
    let paired = pair_with_host(&endpoint, &qr, &keys, "Phone", now_unix_ms())
        .await
        .unwrap();
    let (phone, mut inbound) = connect_managed(&endpoint, &paired, keys, true)
        .await
        .unwrap();

    let project = run(&host, register(&home.repository("sentinel-shop")))
        .await
        .unwrap();
    let action = TaskAction::Create {
        project: project.id.clone(),
        brief: Brief {
            title: "sentinel-title".into(),
            goal: "sentinel-goal".into(),
            criteria: vec!["sentinel-criterion".into()],
            delivery: Some("sentinel-branch".into()),
        },
        source: None,
        parent: None,
    };
    let task = run(&host, action).await.unwrap();

    let mut heard = vec![format!("{:?}", host.snapshot().await.unwrap())];
    let thread = json!({ "threadId": "thread-main" });
    for (method, params) in [
        ("status", json!({})),
        ("board.view", json!({})),
        ("board.view", thread.clone()),
        (
            "thread.open",
            json!({ "botId": "boki", "requestId": "open", "title": "Another chat" }),
        ),
        ("thread.report", thread.clone()),
        ("thread.markViewed", thread),
        ("activity.cards", json!({})),
        ("activity.card", json!({ "taskId": task.id })),
    ] {
        let answer: Value = phone.call(method, params).await.unwrap();
        assert_eq!(answer["ok"], true, "{method}: {answer}");
        // An answer names the id that the phone itself sent.
        heard.push(answer.to_string().replace(&task.id, ""));
    }
    for method in ["tasks", "task.command", "tasks.view"] {
        let answer = phone.call(method, json!({})).await.unwrap();
        assert_eq!(answer["ok"], false, "{method}: {answer}");
    }
    let mut events = 0;
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(500), inbound.recv()).await
    {
        if let PhoneInbound::Event(event) = event {
            events += 1;
            heard.push(event.to_string());
        }
    }
    assert!(events > 0, "the phone listens");
    for heard in heard {
        for secret in ["sentinel", task.id.as_str(), project.id.as_str()] {
            assert!(!heard.contains(secret), "{secret} in {heard}");
        }
    }
    phone.close();
    host.shutdown().await;
}

#[tokio::test]
async fn a_host_without_either_dependency_cannot_write_tasks() {
    let home = Home::new();
    let repo = home.repository("local");
    let config =
        PersonalHostConfig::new(home.root.join("missing-hc"), "boki-desktop", Home::tenant())
            .with_runtime_source(RuntimeSource::Disabled)
            .with_github_cli(home.code.gh());
    let host = open_real_host(config);
    assert!(matches!(
        run(&host, register(&repo)).await,
        Err(TaskError::Dependency(DependencyError::CoreMissing))
    ));
    let host = home.open();
    for (state, expected) in [
        ("login", DependencyError::GhLogin),
        ("limited", DependencyError::GhLimited),
        ("offline", DependencyError::GhOffline),
    ] {
        home.code.state(state);
        let denied = run(&host, register(&repo)).await;
        assert!(
            matches!(denied,Err(TaskError::Dependency(actual)) if expected==actual),
            "{denied:?}"
        );
    }
    home.code.state("ok");
    assert!(all(&host).await.projects.is_empty());
    git(&repo, &["remote", "remove", "origin"]);
    assert!(matches!(
        run(&host, register(&repo)).await,
        Err(TaskError::Refused(_))
    ));
    home.code.connect(&repo, "sample/first");
    let registered = run(&host, register(&repo)).await.unwrap();
    home.code.state("revoked");
    assert!(matches!(
        run(&host, create(&registered.id, "Not accepted")).await,
        Err(TaskError::RepositoryUnavailable)
    ));
    home.code.state("ok");
    let available = home.repository("independent");
    home.code.connect(&available, "sample/second");
    let other = run(&host, register(&available)).await.unwrap();
    home.code.state("revoked-first");
    let list = all(&host).await;
    assert_eq!(
        list.projects_needing_verification,
        [registered.id.clone()].into()
    );
    assert!(matches!(
        run(&host, create(&registered.id, "Still refused")).await,
        Err(TaskError::RepositoryUnavailable)
    ));
    let task = run(&host, create(&other.id, "Continue")).await.unwrap();
    assert_eq!(all(&host).await.tasks[0].id, task.id);
    home.code.state("ok");
    assert!(all(&host).await.projects_needing_verification.is_empty());
    home.code.state("changed-viewer");
    assert!(matches!(
        host.tasks(TaskQuery::default()).await,
        Err(TaskError::Dependency(DependencyError::GhLogin))
    ));
}

#[tokio::test]
async fn a_board_read_cannot_adopt_another_account_midway() {
    use std::os::unix::fs::PermissionsExt as _;

    use boki_app::tasks::{HostStep, Submission};

    let home = Home::new();
    let repo = home.repository("shop");
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "Base"]);
    let head = || {
        let result = Command::new("/usr/bin/git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(result.status.success());
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    };
    let base = head();
    home.code.set_sha(&base);
    git(&repo, &["commit", "--allow-empty", "-qm", "Candidate"]);
    let candidate = head();
    git(&repo, &["reset", "--hard", &base]);

    let bin = home.root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let script = |name: &str, text: &str| {
        let path = bin.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    };
    // Stage calculation reads the delivery ref before the board verifies its projects.
    script(
        "git",
        r#"#!/bin/sh
case "$*" in
  *for-each-ref*refs/heads/main*)
    touch "$PROJECTION_SYNC/stages"
    until [ -f "$PROJECTION_SYNC/continue" ]; do sleep 0.02; done ;;
esac
exec /usr/bin/git "$@"
"#,
    );
    let gh = script(
        "gh",
        r#"#!/bin/sh
if [ -f "$PROJECTION_SYNC/account-b" ]; then
  "$PROJECTION_GH" "$@" | sed -e 's/"id":17/"id":18/g' -e 's/"databaseId":17/"databaseId":18/g'
else
  exec "$PROJECTION_GH" "$@"
fi
"#,
    );
    let mut environment = common::code::environment(&home.root);
    environment.insert(
        "PATH".into(),
        std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap(),
    );
    environment.insert("PROJECTION_SYNC".into(), home.root.clone().into());
    environment.insert("PROJECTION_GH".into(), home.code.gh().into());
    let data = home.root.join("data");
    let host = open_real_host(
        PersonalHostConfig::new(&data, "boki-desktop", Home::tenant())
            .with_runtime_source(RuntimeSource::Disabled)
            .with_code_socket(home.code.socket())
            .with_github_cli(gh)
            .with_user_environment(environment),
    );
    let project = run(&host, register(&repo)).await.unwrap();
    let task = run(
        &host,
        TaskAction::Create {
            project: project.id.clone(),
            brief: Brief {
                delivery: Some("main".into()),
                ..brief("Verify this version")
            },
            source: None,
            parent: None,
        },
    )
    .await
    .unwrap();

    let store = Arc::new(SqliteStore::open(&data.join("host/byok.sqlite")).unwrap());
    let tasks = TaskStore::new(store.clone(), Home::tenant());
    let now = now_unix_ms();
    let basis = tasks.basis(&task.id).await.unwrap();
    let submission = Submission {
        attempt: basis.record.attempt(),
        replaces: None,
        base: base.clone(),
        commit: candidate,
        told: basis.record.revision(),
        implementers: vec![boki_app::tasks::By::User],
        limits: String::new(),
    };
    tasks
        .evidence()
        .host(
            "have-a-candidate",
            HostStep::Submit(submission),
            &basis.facts(Some(base.clone()), now).unwrap(),
        )
        .await
        .unwrap();
    // Reopen an existing, finished attempt. Rendering its stage needs no Worker.
    let row = RowChange {
        area: "boki.code_run".into(),
        key: task.id.clone(),
        expected: None,
        body: json!({
            "format": 3, "task": task.id, "revision": task.revision,
            "project_revision": project.revision, "common": repo.join(".git"),
            "git_dir": repo.join(".git"), "core": "fixture", "attempt": 1,
            "brief": "", "told": 0,
            "report": { "phase": "Ended", "summary": "", "generation": 1, "thread": "code-fixture",
                "base": base, "checkout": repo, "diff": "" }
        })
        .to_string(),
        places: vec![byok_store::runs::Place {
            index: "runs".into(),
            group: "".into(),
            at: now,
        }],
        wake: None,
    };
    write_rows(&*store, &Home::tenant(), vec![], vec![row])
        .await
        .unwrap();

    let query = host.tasks(TaskQuery::default());
    let change_account = async {
        let reached_stages = tokio::time::timeout(Duration::from_secs(10), async {
            while !home.root.join("stages").exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if reached_stages.is_err() {
            std::fs::write(home.root.join("continue"), "").unwrap();
            panic!("board stage lookup did not reach the Git gate");
        }

        std::fs::write(home.root.join("account-b"), "").unwrap();
        let preview = host
            .preview_project(repo.to_str().unwrap(), Some("origin"), None)
            .await;
        std::fs::write(home.root.join("continue"), "").unwrap();
        assert_eq!(preview.unwrap().binding.unwrap().account_id, 18);
    };
    let (view, ()) = tokio::join!(query, change_account);
    assert!(matches!(view, Err(TaskError::BindingChanged)), "{view:?}");

    // A fresh read may use account B, leaving just the project bound to A in need of verification.
    let refreshed = all(&host).await;
    assert_eq!(refreshed.projects_needing_verification, [project.id].into());
    host.shutdown().await;
}

#[tokio::test]
async fn moving_a_repository_keeps_its_tasks_off_the_replacement() {
    let home = Home::new();
    let host = home.open();
    let repo = home.repository("local");
    git(
        &repo,
        &[
            "remote",
            "add",
            "upstream",
            "git@github.com:sample/second.git",
        ],
    );
    assert!(matches!(
        run(&host, register(&repo)).await,
        Err(TaskError::Refused(_))
    ));
    let preview = host
        .preview_project(repo.to_str().unwrap(), Some("origin"), None)
        .await
        .unwrap();
    let confirm = TaskAction::Confirm {
        project: preview.clone(),
    };
    home.code.set_sha(&"b".repeat(40));
    assert!(matches!(
        run(&host, confirm.clone()).await,
        Err(TaskError::BindingChanged)
    ));
    home.code.set_sha(&"a".repeat(40));
    let first = run(&host, confirm).await.unwrap();
    let old = run(&host, create(&first.id, "Only in first"))
        .await
        .unwrap();
    let moved = home.root.join("moved");
    std::fs::rename(&repo, &moved).unwrap();
    home.repository("local");
    home.code.connect(&repo, "sample/second");
    assert!(matches!(
        run(&host, register(&repo)).await,
        Err(TaskError::BindingChanged)
    ));
    assert!(matches!(
        run(&host, change(&old, TaskChange::Cancel)).await,
        Err(TaskError::BindingChanged)
    ));
    let relocate = |confirmed| TaskAction::Rebind {
        project: first.id.clone(),
        revision: first.revision,
        confirmed,
    };
    let wrong = host
        .preview_project(repo.to_str().unwrap(), None, None)
        .await
        .unwrap();
    assert!(matches!(
        run(&host, relocate(wrong)).await,
        Err(TaskError::BindingChanged)
    ));
    let right = host
        .preview_project(moved.to_str().unwrap(), Some("origin"), None)
        .await
        .unwrap();
    let rebound = run(&host, relocate(right)).await.unwrap();
    assert_eq!(rebound.id, first.id);
    let second = run(&host, register(&repo)).await.unwrap();
    assert_ne!(second.id, first.id);
    let query = |id| TaskQuery {
        project: Some(id),
        limit: 10,
        ..TaskQuery::default()
    };
    assert!(host.tasks(query(second.id)).await.unwrap().tasks.is_empty());
    assert_eq!(
        titles(&host.tasks(query(first.id)).await.unwrap()),
        ["Only in first"]
    );
}

#[tokio::test]
async fn an_unbound_project_needs_a_new_confirmation_and_keeps_its_tasks() {
    let home = Home::new();
    let host = home.open();
    let repo = home.repository("legacy");
    let registered = run(&host, register(&repo)).await.unwrap();
    run(&host, create(&registered.id, "Existing task"))
        .await
        .unwrap();
    host.shutdown().await;
    drop(host);
    let file = home.root.join("data/host/byok.sqlite");
    let store = SqliteStore::open(&file).unwrap();
    let tenant = Home::tenant();
    let key = registered.id.clone();
    let row = store
        .load_row(&tenant, "boki.project", &key)
        .await
        .unwrap()
        .unwrap();
    let mut json: Value = serde_json::from_str(&row.value).unwrap();
    json["format"] = 1.into();
    json.as_object_mut().unwrap().remove("binding");
    let change = RowChange {
        area: "boki.project".into(),
        key: key.clone(),
        expected: Some(row.revision),
        body: json.to_string(),
        places: vec![byok_store::runs::Place {
            index: "all".into(),
            group: "".into(),
            at: 1,
        }],
        wake: None,
    };
    write_rows(&store, &tenant, vec![], vec![change])
        .await
        .unwrap();
    drop(store);
    let host = home.open();
    let before = all(&host).await;
    assert_eq!(titles(&before), ["Existing task"]);
    let legacy = &before.projects[0];
    assert!(legacy.binding.is_none());
    assert!(matches!(
        run(&host, create(&key, "Not allowed")).await,
        Err(TaskError::BindingChanged)
    ));
    assert!(matches!(
        run(&host, register(&repo)).await,
        Err(TaskError::BindingChanged)
    ));
    let confirmed = host
        .preview_project(repo.to_str().unwrap(), None, None)
        .await
        .unwrap();
    run(
        &host,
        TaskAction::Rebind {
            project: key.clone(),
            revision: legacy.revision,
            confirmed,
        },
    )
    .await
    .unwrap();
    run(&host, create(&key, "After binding")).await.unwrap();
    assert_eq!(
        titles(&all(&host).await),
        ["Existing task", "After binding"]
    );
}

/// Use a private hc server and this repository's existing GitHub authorization.
/// All project/task writes go to the temporary Host, never the working tree or GitHub.
#[tokio::test]
#[ignore = "requires BOKI_HC_SOCKET for an isolated hc and authenticated gh read access to aimpact-inc/boki"]
async fn real_hc_and_github_verify_a_project_before_the_host_registers_it() {
    let socket =
        PathBuf::from(std::env::var_os("BOKI_HC_SOCKET").expect("isolated BOKI_HC_SOCKET"));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let open = || {
        let config = PersonalHostConfig::new(root.join("data"), "boki-desktop", Home::tenant())
            .with_runtime_source(RuntimeSource::Disabled)
            .with_code_socket(socket.clone());
        open_real_host(config)
    };
    let host = open();
    let preview = host
        .preview_project(env!("CARGO_MANIFEST_DIR"), Some("origin"), Some("main"))
        .await
        .unwrap();
    let binding = preview.binding.as_ref().unwrap();
    assert_eq!(binding.host, "github.com");
    assert_eq!(binding.repository_id, 1_502_991_783);
    assert_eq!(binding.full_name, "aimpact-inc/boki");
    assert_eq!(binding.remote, "origin");
    assert_eq!(preview.target.as_deref(), Some("main"));
    let saved = run(
        &host,
        TaskAction::Confirm {
            project: preview.clone(),
        },
    )
    .await
    .unwrap();
    let task = run(&host, create(&saved.id, "Isolated readback"))
        .await
        .unwrap();
    host.shutdown().await;
    drop(host);
    let reopened = open();
    let view = all(&reopened).await;
    assert_eq!(view.projects[0].binding, preview.binding);
    assert_eq!(view.tasks[0].project, saved.id);
    assert_eq!(view.tasks[0].id, task.id);
    let link = || TaskAction::Create {
        project: saved.id.clone(),
        brief: brief("Linked change"),
        source: Some(Source::GitHub(GitHubNumber { number: 89 })),
        parent: None,
    };
    let first = run(&reopened, link()).await.unwrap();
    let again = run(&reopened, link()).await.unwrap();
    assert!(first.created && !again.created);
    assert_eq!(first.id, again.id);
    let tasks = all(&reopened).await.tasks;
    assert_eq!(tasks.len(), 2);
    let linked = tasks.iter().find(|t| t.id == first.id).unwrap();
    let Some(Source::GitHub(pr)) = &linked.source else {
        panic!("expected a verified GitHub source");
    };
    assert_eq!(pr.object_type, GitHubType::PullRequest);
    assert_eq!(pr.repository_id, 1_502_991_783);
    assert!(!pr.node_id.is_empty());
    reopened.shutdown().await;
}

/// ADR-0008, point 9: the Host starts before Boki has settled on a core, and stays with that one.
#[tokio::test]
async fn a_host_goes_on_with_the_settled_core_once_it_runs() {
    let home = Home::new();
    let repo = home.repository("shop");
    let (settle, socket) = CoreSocket::settling();
    let config = PersonalHostConfig::new(home.root.join("data"), "boki-desktop", Home::tenant())
        .with_runtime_source(RuntimeSource::Disabled)
        .with_code_socket(socket)
        .with_github_cli(home.code.gh());
    let host = open_real_host(config);
    host.snapshot().await.unwrap();
    let refused = async || match run(&host, register(&repo)).await {
        Err(TaskError::Dependency(why)) => why,
        other => panic!("{other:?}"),
    };
    assert_eq!(refused().await, DependencyError::Checking);
    let later = home.code.socket().with_file_name("later.sock");
    settle.at(later.clone());
    assert_eq!(refused().await, DependencyError::CoreUnavailable);
    std::fs::rename(home.code.socket(), later).unwrap();
    run(&host, register(&repo)).await.unwrap();
    let projects = all(&host).await.projects;
    assert_eq!(projects[0].core_id.as_deref(), Some("fixture"));
    host.shutdown().await;
}

#[tokio::test]
async fn changing_cores_needs_confirmation_even_when_the_repository_and_account_match() {
    let mut home = Home::new();
    let folder = home.repository("shop");
    let host = home.open();
    let project = run(&host, register(&folder)).await.unwrap();
    host.shutdown().await;
    drop(host);
    home.code = CodeFixture::on_core("other");
    let host = home.open();
    assert!(matches!(
        run(&host, create(&project.id, "unconfirmed")).await,
        Err(TaskError::BindingChanged)
    ));
    let confirmed = host
        .preview_project(folder.to_str().unwrap(), Some("origin"), None)
        .await
        .unwrap();
    assert_eq!(confirmed.core_id.as_deref(), Some("other"));
    let bound = run(
        &host,
        TaskAction::Rebind {
            project: project.id.clone(),
            revision: project.revision,
            confirmed,
        },
    )
    .await
    .unwrap();
    assert_eq!(project.id, bound.id);
    run(&host, create(&project.id, "confirmed")).await.unwrap();
    assert_eq!(titles(&all(&host).await), ["confirmed"]);
}

#[tokio::test]
async fn managed_code_outbox_entries_stay_out_of_personal_inbox_and_retire() {
    use byok_bot_collaboration::outbox::{OWNER_OPEN, OWNER_SEQ, Outbox, THREAD_ACTIVE};
    use byok_bot_collaboration::rules::outbox::{OpenItem, open_item};
    use byok_bot_collaboration::rules::{Attention, Audience, Subject};
    use byok_bot_collaboration::{BotId, PersonId, ThreadId, TurnId};
    use byok_store::runs::Place;

    let home = Home::new();
    let host = home.open();
    host.bootstrap_host().await.unwrap();
    let before = host.inbox_head().await.unwrap();
    host.shutdown().await;
    drop(host);

    let file = home.root.join("data/host/byok.sqlite");
    let store = Arc::new(SqliteStore::open(&file).unwrap());
    let tenant = Home::tenant();
    let owner = PersonId::new("owner").unwrap();
    let bot = BotId::new("boki").unwrap();
    let now = now_unix_ms();
    let row = |seq: u64, turn: &str, thread: &str| {
        let item = open_item(
            OpenItem {
                subject: Subject::Answer {
                    turn: TurnId::new(turn).unwrap(),
                },
                owner: owner.clone(),
                bot: bot.clone(),
                thread: ThreadId::new(thread).unwrap(),
                audience: Audience::DirectOwner,
                attention: Attention::L1,
            },
            seq,
            now,
        )
        .unwrap();
        RowChange {
            area: "bot.outbox_item".into(),
            key: item.subject.key(),
            expected: None,
            body: serde_json::to_string(&item).unwrap(),
            places: vec![
                Place {
                    index: OWNER_SEQ.into(),
                    group: owner.to_string(),
                    at: item.change_seq,
                },
                Place {
                    index: OWNER_OPEN.into(),
                    group: owner.to_string(),
                    at: item.created_at,
                },
                Place {
                    index: THREAD_ACTIVE.into(),
                    group: item.thread.to_string(),
                    at: item.created_at,
                },
            ],
            wake: None,
        }
    };
    let changes = vec![
        row(
            before + 1,
            "turn-code-1",
            "code-00000000000000000000000000000001",
        ),
        row(before + 2, "turn-main-1", "thread-main"),
    ];
    write_rows(store.as_ref(), &tenant, vec![], changes)
        .await
        .unwrap();
    drop(store);

    let host = home.open();
    let (_, changed) = host.inbox_since(before).await.unwrap();
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0].thread.as_str(), "thread-main");

    let snap = host.snapshot().await.unwrap();
    assert_eq!(snap.board.inbox.len(), 1, "{:?}", snap.board.inbox);
    assert_eq!(snap.board.inbox[0].thread.as_str(), "thread-main");
    host.shutdown().await;
    drop(host);

    let store = Arc::new(SqliteStore::open(&file).unwrap());
    let open = Outbox::new(store)
        .open(&tenant, &owner, byok_bot_collaboration::views::PAGE_MAX)
        .await
        .unwrap();
    assert!(
        open.iter()
            .all(|item| !item.thread.as_str().starts_with("code-")),
        "finished code outbox row should be retired: {open:?}"
    );
}
