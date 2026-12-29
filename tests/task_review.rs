//! Reviewers of a version, at the boundary of the Host: the real Device, Worker and runtime, real
//! repositories, and stand-ins for `hc`, GitHub and the model.
#![cfg(target_os = "macos")]

mod common;

use boki_app::bridge::PersonalHostBridge;
use boki_app::managed::{Action, Work, WorkAction};
use boki_app::tasks::{Candidate, Stage, TaskDone, TaskError};
use common::shop::*;
use serde_json::json;

const PASS: &str = r#"{"verdict": "pass", "findings": []}"#;

async fn ask(
    host: &PersonalHostBridge,
    task: &TaskDone,
    version: &Candidate,
) -> Result<Work, TaskError> {
    let candidate = version.id.clone();
    let action = WorkAction::AskReviews { candidate };
    host.work(&task.id, action).await
}

/// Nobody works, and nobody is waited for.
async fn over(host: &PersonalHostBridge, task: &TaskDone) -> Work {
    until("the reviewers are done", async || {
        let work = look(host, task).await;
        work.reviewing.is_none().then_some(work)
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_bot_with_one_model_gets_a_review_from_text_alone() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    set(&host, &project, 0, vec![check("Tests", "test -f a.txt")]).await;
    let task = create(
        &host,
        &project,
        "Prices",
        None,
        &[makes("a.txt", "the new line")],
    )
    .await;
    let made = version(&host, &task, Action::Start).await;
    checked(&host, &task, &made).await;
    shop.model.say(PASS);
    ask(&host, &task, &made).await.unwrap();
    let work = until("an answer", async || {
        let work = look(&host, &task).await;
        (work.verdict.stage != Stage::InReview).then_some(work)
    })
    .await;
    assert_eq!(work.verdict.stage, Stage::ToAccept, "{work:#?}");

    let questions = shop.model.questions();
    let [question] = questions.as_slice() else {
        panic!("{questions:?}")
    };
    assert!(
        question.get("tools").is_none_or(|it| *it == json!([])),
        "{question}"
    );
    let sent = question.to_string();
    assert!(sent.contains("+the new line"), "{sent}");
    let here = shop.root.to_str().unwrap();
    assert!(!sent.contains(here), "{sent}");
    over(&host, &task).await;
    host.shutdown().await;
}
