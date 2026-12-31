//! What the bot that reports to the owner hears about Code: at the boundary of the Host, with real
//! repositories and stand-ins for `hc`, GitHub and the model.
#![cfg(target_os = "macos")]

mod common;

use boki_app::board::{BoardAction, CodeWait, Control};
use boki_app::bridge::PersonalHostBridge;
use boki_app::managed::{Action, Limit, Phase};
use boki_app::store::ProviderDraft;
use boki_app::tasks::{Brief, Stage, TaskAction, TaskDone, TaskQuery};
use byok_remote::{PhoneClient, RemoteEndpoint, pair_with_host};
use byok_store::SqliteStore;
use byok_wire::direct_channel::QrPayload;
use common::host::generate_phone_keys;
use common::model::{LIMIT, text};
use common::shop::*;
use serde_json::{Value, json};

async fn tell_chief(host: &PersonalHostBridge, project: &str, revision: u64, on: bool) {
    let query = TaskQuery {
        limit: 1,
        ..TaskQuery::default()
    };
    let mut all = host.tasks(query).await.unwrap().projects.into_iter();
    let shown = all.find(|it| it.id == project).unwrap().revision;
    let action = TaskAction::TellChief {
        project: project.into(),
        revision,
        on: on.then_some(shown),
    };
    command(host, &format!("chief-{project}-{revision}-{on}"), action)
        .await
        .unwrap();
}

async fn chief(host: &PersonalHostBridge, channel: Option<&str>, bot: Option<&str>) {
    let action = BoardAction::Chief {
        channel: channel.map(Into::into),
        bot: bot.map(Into::into),
    };
    host.board_action(action).await.unwrap();
}

async fn answered(host: &PersonalHostBridge, words: &str) {
    until("the bot has answered", async || {
        let all = host.snapshot().await.unwrap().messages;
        let turn = all.iter().find(|it| it.text == words)?.turn_id.clone();
        let is_answer = |it: &&_| {
            let it: &&boki_app::bridge::HostMessageSnapshot = it;
            it.turn_id == turn && it.text != words
        };
        all.iter().find(is_answer).map(|_| ())
    })
    .await;
}

/// What the model gets with this message of the owner.
async fn asks(shop: &Shop, host: &PersonalHostBridge, words: &str) -> String {
    let at = byok_remote::now_unix_ms();
    host.submit_owner_message("thread-main", words, None, words, at)
        .await
        .unwrap();
    answered(host, words).await;
    heard(shop, words)
}

fn heard(shop: &Shop, words: &str) -> String {
    let requests = shop.model.requests();
    let of_user = requests.iter().rev().find_map(|request| {
        let messages = request["messages"].as_array()?;
        let last = messages.iter().rev().find(|it| it["role"] == "user")?;
        Some(text(&last["content"])).filter(|it| it.contains(words))
    });
    of_user.unwrap()
}

/// The counts of the kinds that have any, as `open/new`.
fn counts(heard: &str) -> Vec<String> {
    let Some((_, rest)) = heard.split_once("<code_status>") else {
        return vec![];
    };
    // It is one JSON string within the message.
    let rest = rest.split("</code_status>").next().unwrap();
    let line = rest.trim_end_matches("\\n").rsplit("\\n").next().unwrap();
    let counts: Value = serde_json::from_str(&line.replace("\\\"", "\"")).unwrap();
    let Some(counts) = counts.as_object() else {
        return vec![counts.to_string()];
    };
    let any = counts
        .iter()
        .filter(|(_, it)| **it != json!({"open": 0, "new": 0}));
    let mut all: Vec<_> = any
        .map(|(kind, it)| format!("{kind} {}/{}", it["open"], it["new"]))
        .collect();
    all.sort();
    all
}

async fn waits_for_approval(host: &PersonalHostBridge, project: &str, title: &str) -> TaskDone {
    let before = host.snapshot().await.unwrap().pending_approvals.len();
    let task = create(host, project, title, None, &[makes("secret-file.txt", "x")]).await;
    host.manage(&task.id, task.revision, Action::Start)
        .await
        .unwrap();
    until("it asks", async || {
        let asks = host.snapshot().await.unwrap().pending_approvals;
        (asks.len() > before).then_some(())
    })
    .await;
    task
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_chief_hears_numbers_alone_and_each_change_once() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = waits_for_approval(&host, &project, "Zanzibar").await;

    // Nobody reports to the owner, and then nobody has allowed it for this project.
    tell_chief(&host, &project, 0, true).await;
    assert_eq!(counts(&asks(&shop, &host, "one").await), [""; 0]);
    tell_chief(&host, &project, 1, false).await;
    chief(&host, None, Some("boki")).await;
    assert_eq!(counts(&asks(&shop, &host, "two").await), [""; 0]);

    tell_chief(&host, &project, 2, true).await;
    let told = asks(&shop, &host, "three").await;
    assert_eq!(counts(&told), ["needs_approval 1/1"]);
    let (_, told) = told.split_once("<code_status>").unwrap();
    let repository = shop.repo.file_name().unwrap().to_str().unwrap();
    for secret in ["Zanzibar", "secret-file", repository, &project, &task.id] {
        assert!(!told.contains(secret), "{secret} in {told}");
    }
    assert_eq!(counts(&asks(&shop, &host, "four").await), [""; 0]);

    // Another Chief has heard nothing yet. One of a channel has no claim on the projects.
    chief(&host, None, None).await;
    let channel = BoardAction::Channel {
        id: "team".into(),
        name: "Team".into(),
        announcement: String::new(),
    };
    host.board_action(channel).await.unwrap();
    chief(&host, Some("team"), Some("boki")).await;
    assert_eq!(counts(&asks(&shop, &host, "five").await), [""; 0]);
    chief(&host, None, Some("boki")).await;
    assert_eq!(
        counts(&asks(&shop, &host, "six").await),
        ["needs_approval 1/1"]
    );

    // It makes a version, which waits for nobody until its check fails.
    approve(&host).await;
    assert_eq!(end(&host, &task).await.phase, Phase::Ended);
    let made = look(&host, &task).await.verdict.stage;
    assert_eq!(made, Stage::Verifying);
    assert_eq!(counts(&asks(&shop, &host, "seven").await), [""; 0]);
    set(&host, &project, 0, vec![check("never", "false")]).await;
    let made = look(&host, &task).await.verdict.candidate.unwrap();
    checked(&host, &task, &made).await;
    assert_eq!(counts(&asks(&shop, &host, "eight").await), ["failed 1/1"]);
    let inbox = host.waiting_code_tasks().await.unwrap();
    let [it] = inbox.as_slice() else {
        panic!("{inbox:?}")
    };
    assert_eq!((&it.task.id, it.why), (&task.id, CodeWait::Failed));
    host.shutdown().await;
}

/// Runs a task for which the service has no more, and says what the Inbox knows of the limit then.
async fn limited(host: &PersonalHostBridge, project: &str, title: &str, after: &str) -> Limited {
    let action = TaskAction::Create {
        project: project.into(),
        brief: Brief {
            title: title.into(),
            goal: format!("{LIMIT}{after}"),
            ..Brief::default()
        },
        source: None,
        parent: None,
    };
    let task = command(host, title, action).await.unwrap();
    let began = byok_remote::now_unix_ms();
    assert_eq!(
        attempt(host, &task, Action::Start).await.phase,
        Phase::Failed
    );
    Limited {
        id: task.id,
        ran: began..=byok_remote::now_unix_ms(),
    }
}

struct Limited {
    id: String,
    ran: std::ops::RangeInclusive<u64>,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_tasks_that_the_same_limit_stopped_have_an_equal_one() {
    const HOURS: u64 = 9_000;
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    // They are alike but for the key, so they are two accounts.
    for (name, key) in [("local", "sk-first-account"), ("twin", "sk-other-account")] {
        let service = ProviderDraft {
            name: name.into(),
            vendor: Some("opencode-go".into()),
            protocol: "openai-chat".into(),
            base_url: shop.url.clone(),
            model: "test".into(),
            ..ProviderDraft::default()
        };
        host.save_provider_draft(&service, key).unwrap();
    }
    let works_with = async |name: &str| {
        host.board_action(BoardAction::Manage(Control::TaskModel {
            bot: "boki".into(),
            provider: Some(name.into()),
        }))
        .await
        .unwrap();
    };
    tell_chief(&host, &project, 0, true).await;
    chief(&host, None, Some("boki")).await;

    works_with("local").await;
    let one = limited(&host, &project, "One", "9000").await;
    let two = limited(&host, &project, "Two", "9000").await;
    let week = limited(&host, &project, "Week", "90000").await;
    let untold = limited(&host, &project, "Untold", "").await;
    works_with("twin").await;
    let twin = limited(&host, &project, "Twin", "9000").await;

    let inbox = host.waiting_code_tasks().await.unwrap();
    assert_eq!(inbox.len(), 5);
    let of = |task: &Limited| -> Option<Limit> {
        let it = inbox.iter().find(|it| it.task.id == task.id).unwrap();
        assert_eq!(it.why, CodeWait::Failed);
        it.limit.clone()
    };
    let first = of(&one).unwrap();
    assert_eq!(
        (first.service.name.as_str(), first.scope.as_str()),
        ("local", "account")
    );
    // The service tells whole seconds.
    let resets = one.ran.start() / 1000 * 1000 + HOURS * 1000..=one.ran.end() + HOURS * 1000 + 1000;
    assert!(resets.contains(&first.resets_at), "{first:?} {resets:?}");
    assert_eq!(of(&two), Some(first.clone()));
    assert!(of(&week).unwrap().resets_at > first.resets_at + HOURS * 1000);
    assert_eq!(of(&untold), None);
    assert_eq!(of(&twin).unwrap().service.name, "twin");
    // Each of them has failed.
    assert_eq!(counts(&asks(&shop, &host, "one").await), ["failed 5/5"]);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_did_not_reach_the_chief_is_said_again() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    tell_chief(&host, &project, 0, true).await;
    chief(&host, None, Some("boki")).await;
    let one = create(&host, &project, "One", None, &[]).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    // Only another version of Boki can read this run.
    put(
        &store,
        "boki.code_run",
        &one.id,
        &json!({"format": 99}),
        &[],
    )
    .await;

    // The service does not answer, and the owner gives up.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", silent.local_addr().unwrap());
    host.save_provider("local", "openai-chat", &url, "test", KEY)
        .unwrap();
    let at = byok_remote::now_unix_ms();
    let turn = host
        .submit_owner_message("thread-main", "lost", None, "lost", at)
        .await
        .unwrap();
    let ended = host.cancel_turn("thread-main", &turn).await.unwrap();
    assert_eq!(ended, "cancelled");
    host.save_provider("local", "openai-chat", &shop.url, "test", KEY)
        .unwrap();
    let told = asks(&shop, &host, "again").await;
    assert_eq!(counts(&told), ["state_unknown 1/1"]);
    // The Inbox of Code has the same, with the task itself, and nothing for another account.
    let inbox = async || {
        let all = host.waiting_code_tasks().await.unwrap().into_iter();
        all.map(|it| (it.task.id, it.why)).collect::<Vec<_>>()
    };
    assert_eq!(inbox().await, [(one.id.clone(), CodeWait::StateUnknown)]);
    shop.code.state("account-b");
    host.preview_project(shop.repo.to_str().unwrap(), Some("origin"), None)
        .await
        .unwrap();
    assert_eq!(inbox().await, []);
    shop.code.state("ok");
    host.preview_project(shop.repo.to_str().unwrap(), Some("origin"), None)
        .await
        .unwrap();

    let two = create(&host, &project, "Two", None, &[]).await;
    put(
        &store,
        "boki.code_run",
        &two.id,
        &json!({"format": 99}),
        &[],
    )
    .await;
    // The same message again is not a new one, and brings nothing.
    let at = byok_remote::now_unix_ms();
    host.submit_owner_message("thread-main", "again", None, "again", at)
        .await
        .unwrap();
    let told = asks(&shop, &host, "more").await;
    assert_eq!(counts(&told), ["state_unknown 2/1"]);

    // What the owner writes goes even when Boki can't tell what the Chief has heard.
    put(&store, "boki.chief_code", "boki", &json!("?"), &[]).await;
    let told = asks(&shop, &host, "still").await;
    assert_eq!(counts(&told), [r#""unknown""#]);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_goes_without_waiting_for_a_repository_that_does_not_answer() {
    let shop = Shop::new().await;
    shop.stand_before_git();
    let host = shop.open().await;
    let project = shop.project(&host).await;
    tell_chief(&host, &project, 0, true).await;
    chief(&host, None, Some("boki")).await;
    let calls = [makes("a.txt", "a")];
    let task = create(&host, &project, "One", Some("main"), &calls).await;
    version(&host, &task, Action::Start).await;
    // Not that there is nothing.
    let away = shop.root.join("away");
    std::fs::rename(&shop.repo, &away).unwrap();
    let told = asks(&shop, &host, "one").await;
    assert_eq!(counts(&told), ["state_unknown 1/1"]);
    std::fs::rename(&away, &shop.repo).unwrap();
    shop.around("before", "sleep 20");
    let told = asks(&shop, &host, "two").await;
    assert_eq!(counts(&told), [r#""unknown""#]);
    assert_eq!(counts(&asks(&shop, &host, "three").await), [""; 0]);
    shop.calm();
    let told = asks(&shop, &host, "four").await;
    assert!(told.contains("needs_approval"), "{told}");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_from_the_phone_brings_no_numbers() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    tell_chief(&host, &project, 0, true).await;
    chief(&host, None, Some("boki")).await;
    waits_for_approval(&host, &project, "Zanzibar").await;

    let port = host.enable_remote().await.unwrap().port();
    let endpoint = RemoteEndpoint::LoopbackWs { port };
    let pairing = host.start_pairing("https://boki-tunnel.example").unwrap();
    let qr = QrPayload::decode(&pairing.qr_uri).unwrap();
    let (keys, at) = (generate_phone_keys(), byok_remote::now_unix_ms());
    let paired = pair_with_host(&endpoint, &qr, &keys, "iPhone", at)
        .await
        .unwrap();
    let mut phone = PhoneClient::connect(&endpoint, &paired, keys, false)
        .await
        .unwrap();
    let words = json!({"threadId": "thread-main", "text": "from the phone"});
    let sent = phone.call("thread.send", words).await.unwrap();
    assert_eq!(sent["ok"], true, "{sent}");
    answered(&host, "from the phone").await;
    assert_eq!(counts(&heard(&shop, "from the phone")), [""; 0]);
    assert_eq!(
        counts(&asks(&shop, &host, "here").await),
        ["needs_approval 1/1"]
    );
    host.shutdown().await;
}
