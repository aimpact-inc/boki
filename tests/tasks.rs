//! The tasks that Boki keeps, through the Host: no worker, no model, no `hc` and no GitHub.

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use boki_app::bridge::{PersonalHostBridge, PersonalHostConfig, RuntimeSource};
use boki_app::tasks::{
    Brief, Source, TaskAction, TaskChange, TaskCommand, TaskDone, TaskError, TaskQuery, TaskState,
    TaskTotals, TaskView,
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
    _tmp: TempDir,
    root: PathBuf,
}

impl Home {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        Self { _tmp: tmp, root }
    }

    fn tenant() -> TenantId {
        TenantId::new("tenant-boki").unwrap()
    }

    fn open(&self) -> PersonalHostBridge {
        let config =
            PersonalHostConfig::new(self.root.join("data"), "boki-desktop", Self::tenant())
                .with_runtime_source(RuntimeSource::Disabled);
        open_real_host(config)
    }

    fn repository(&self, name: &str) -> PathBuf {
        let folder = self.root.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        git(&folder, &["init", "-q"]);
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
    let second = run(&host, register(&clone)).await.unwrap();
    assert!(second.created);
    let view = all(&host).await;
    let roots: Vec<_> = view.projects.iter().map(|p| Path::new(&p.root)).collect();
    assert_eq!(roots, [&shop, &clone]);

    // The same issue number in both. Within a project it makes one task.
    let issue = |project: &TaskDone, title: &str| TaskAction::Create {
        project: project.id.clone(),
        brief: brief(title),
        source: Some(Source::Issue {
            host: "github.com".into(),
            repository: "example/shop".into(),
            number: 7,
        }),
        parent: None,
    };
    let here = run(&host, issue(&first, "Here")).await.unwrap();
    let there = run(&host, issue(&second, "There")).await.unwrap();
    assert_ne!(here.id, there.id);
    let again = run(&host, issue(&first, "Here again")).await.unwrap();
    assert_eq!((again.id, again.created), (here.id, false));
    assert_eq!(titles(&all(&host).await), ["Here", "There"]);
    let only = TaskQuery {
        project: Some(second.id),
        limit: 100,
        ..TaskQuery::default()
    };
    assert_eq!(titles(&host.tasks(only).await.unwrap()), ["There"]);

    std::fs::create_dir(home.root.join("notes")).unwrap();
    let none = run(&host, register(&home.root.join("notes"))).await;
    assert!(matches!(none, Err(TaskError::NoRepository)), "{none:?}");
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
        paused: 60,
        cancelled: 30,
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
    let body = json!({ "format": 2, "state": "running" }).to_string();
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
    run(&host, change(&mine, TaskChange::Edit(brief("Still mine"))))
        .await
        .unwrap();
    let kept = store.load_row(&tenant, area, &newer.id).await.unwrap();
    assert_eq!(kept.unwrap().value, body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_changes_at_the_same_time_one_wins() {
    let home = Home::new();
    let host = Arc::new(home.open());
    let project = run(&host, register(&home.repository("shop")))
        .await
        .unwrap();
    let task = run(&host, create(&project.id, "Export")).await.unwrap();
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
