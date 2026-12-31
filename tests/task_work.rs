//! From the run of an agent to a version that its project has checked, at the boundary of the Host:
//! the real Device and Worker, real repositories, and stand-ins for `hc`, GitHub and the model.
#![cfg(target_os = "macos")]

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use boki_app::bridge::PersonalHostBridge;
use boki_app::managed::{Action, Phase, WorkAction};
use boki_app::tasks::{
    Brief, By, Candidate, Check, CheckGap, Missing, Outcome, Rules, Stage, TaskAction, TaskChange,
    TaskDone, TaskError, TaskQuery, Worth,
};
use byok_store::SqliteStore;
use byok_store::runs::{RunStore as _, write_rows};
use common::code::Launched;
use common::model::SUBMIT;
use common::shop::*;
use serde_json::{Value, json};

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
    let agent = |by: &By| matches!(by, By::Agent(agent) if agent.id == "boki" && agent.model.as_deref() == Some("test"));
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
async fn keeping_a_version_moves_no_branch() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = create(&host, &project, "Task", None, &[runs("echo a >a.txt")]).await;
    let made = version(&host, &task, Action::Start).await;
    // The same files make the same commit, so whoever works there can know the name of its ref.
    let name = format!("refs/boki/candidates/{}/{}", task.id, made.commit);
    git(&shop.repo, &["branch", "side"]);
    git(&shop.repo, &["symbolic-ref", &name, "refs/heads/side"]);
    send_back(&host, &task, "back", "Again").await;
    let retry = Action::Retry(inspect(&host, &task).await.generation);
    attempt(&host, &task, retry).await;
    assert_eq!(git(&shop.repo, &["rev-parse", "side"]), made.base);
    assert_eq!(git(&shop.repo, &["rev-parse", &name]), made.commit);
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
    assert_eq!(host.active_code_tasks().await.unwrap(), []);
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
async fn collecting_again_needs_both_services_and_the_original_copy() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = create(
        &host,
        &project,
        "Collect",
        None,
        &[makes("mine.txt", "mine")],
    )
    .await;
    let start = host
        .manage(&task.id, task.revision, Action::Start)
        .await
        .unwrap()
        .unwrap();
    let copy = Path::new(&start.checkout);
    until("approval", async || {
        (!host.snapshot().await.unwrap().pending_approvals.is_empty()).then_some(())
    })
    .await;
    let mut busy = Command::new("/bin/sleep")
        .arg("60")
        .current_dir(copy)
        .spawn()
        .unwrap();
    let held = end(&host, &task).await;
    busy.kill().unwrap();
    busy.wait().unwrap();
    assert_eq!(held.phase, Phase::Held);

    let refs = || {
        git(
            &shop.repo,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/boki/candidates",
            ],
        )
    };
    let collect = async || {
        host.manage(&task.id, task.revision, Action::Collect(held.generation))
            .await
    };
    shop.code.state("offline");
    assert!(matches!(collect().await, Err(TaskError::Dependency(_))));
    assert_eq!(inspect(&host, &task).await, held);
    assert!(refs().is_empty());

    shop.code.state("ok");
    let private = git(copy, &["rev-parse", "--absolute-git-dir"]);
    std::fs::rename(copy.join("mine.txt"), shop.root.join("saved.txt")).unwrap();
    git(&shop.repo, &["worktree", "remove", &held.checkout]);
    git(
        &shop.repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            &held.checkout,
            &held.base,
        ],
    );
    // Both paths match the run, including the path of the private Git directory.
    assert_eq!(git(copy, &["rev-parse", "--absolute-git-dir"]), private);
    write(&copy.join("unrelated.txt"), "someone else's change");
    assert!(matches!(collect().await, Err(TaskError::BindingChanged)));
    assert_eq!(inspect(&host, &task).await, held);
    assert!(refs().is_empty());
    assert!(look(&host, &task).await.verdict.candidate.is_none());
    assert_eq!(git(copy, &["status", "--porcelain"]), "?? unrelated.txt");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pausing_does_not_stop_or_replace_the_running_attempt() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = create(&host, &project, "Pause", None, &[makes("done.txt", "ok")]).await;
    let start = host
        .manage(&task.id, task.revision, Action::Start)
        .await
        .unwrap()
        .unwrap();
    let ask = until("approval", async || {
        host.snapshot()
            .await
            .unwrap()
            .pending_approvals
            .into_iter()
            .find(|a| a.thread_id == start.thread)
    })
    .await;
    let owners = async || {
        host.tasks(TaskQuery {
            approvals_only: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .approval_owners
    };
    let original = owners().await;
    let owner = original.get(&start.thread).unwrap();
    assert_eq!(owner.task.id, task.id);
    assert_eq!(owner.attempt, ask.attempt_id);
    let switch = async |account| {
        shop.code.state(account);
        host.preview_project(shop.repo.to_str().unwrap(), Some("origin"), None)
            .await
            .unwrap();
    };
    switch("account-b").await;
    assert!(owners().await.is_empty());
    switch("ok").await;
    let refreshed = owners().await;
    assert_ne!(refreshed[&start.thread].identity, owner.identity);
    assert_eq!(refreshed[&start.thread].attempt, owner.attempt);

    let change = |revision, change| TaskAction::Change {
        task: task.id.clone(),
        revision,
        change,
    };
    let paused = command(
        &host,
        "pause",
        change(
            task.revision,
            TaskChange::Pause {
                reason: "Wait".into(),
            },
        ),
    )
    .await
    .unwrap();
    assert!(
        host.decide_thread_approval(&ask.thread_id, &ask.approval_id, true, "Approve")
            .await
            .is_err()
    );
    assert!(!Path::new(&start.checkout).join("done.txt").exists());
    assert_eq!(inspect(&host, &paused).await.phase, Phase::Running);
    let resumed = command(&host, "resume", change(paused.revision, TaskChange::Resume))
        .await
        .unwrap();
    let done = end(&host, &resumed).await;
    assert_eq!(done.phase, Phase::Ended, "{done:?}");
    assert_eq!(done.thread, start.thread);
    assert_eq!(done.generation, start.generation);
    assert_eq!(done.checkout, start.checkout);
    assert!(done.diff.contains("done.txt"));
    host.shutdown().await;
}

/// Phones can read what the main conversation answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_main_conversation_is_told_nothing_of_a_code_run() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let told = async |question: &str| {
        let now = byok_remote::now_unix_ms();
        host.submit_owner_message("thread-main", question, None, question, now)
            .await
            .unwrap();
        until("the main conversation asks the model", async || {
            let sent = shop.model.requests().into_iter();
            sent.map(|it| it["messages"].to_string())
                .find(|it| it.contains(question))
        })
        .await
    };
    let calls = [makes("a.txt", "a"), runs("echo swordfish")];
    let task = create(&host, &project, "Hidden", None, &calls).await;
    let begun = host.manage(&task.id, task.revision, Action::Start).await;
    let thread = begun.unwrap().unwrap().thread;
    until("the run asks for its first tool", async || {
        let asks = host.snapshot().await.unwrap().pending_approvals;
        asks.iter().any(|ask| ask.thread_id == thread).then_some(())
    })
    .await;
    let during = told("What goes on?").await;

    assert_eq!(end(&host, &task).await.phase, Phase::Ended);
    let said = shop.model.requests().into_iter().any(|request| {
        let mut messages = request["messages"].as_array().unwrap().iter();
        messages.any(|it| it["role"] == "tool" && it["content"].to_string().contains("swordfish"))
    });
    assert!(said, "the run has it in its answer");
    let after = told("What is new?").await;
    let known = [during, after].map(|told| {
        assert!(told.contains("# State of the Host now"), "{told}");
        let words = [thread.as_str(), "code-", "Code task", "swordfish"];
        words.map(|word| told.contains(word))
    });
    assert_eq!(known, [[false; 4]; 2]);
    host.shutdown().await;
}

/// The model of the main conversation asks for one more turn in this thread. Phones can write to the
/// main conversation, so that these can be words from there.
async fn intrude(host: &PersonalHostBridge, thread: &str, words: &str) {
    let more = json!({"message_thread": [{"threadId": thread, "text": words}]});
    let now = byok_remote::now_unix_ms();
    host.submit_owner_message(
        "thread-main",
        words,
        None,
        &doing(&[call(SUBMIT, more)]),
        now,
    )
    .await
    .unwrap();
    until("the main conversation has answered", async || {
        let now = host.snapshot().await.unwrap();
        let asked = now.messages.iter().find(|it| it.text.contains(words))?;
        let turn = asked.turn_id.clone();
        let mut all = now.messages.iter();
        all.any(|it| it.turn_id == turn && it.author_kind == "assistant")
            .then_some(())
    })
    .await;
}

/// Turns of this thread that no device took on.
async fn declined(host: &PersonalHostBridge, thread: &str, count: usize) {
    until("the turn is refused", async || {
        let all = host.snapshot().await.unwrap().messages.into_iter();
        let failed = all.filter(|it| it.thread_id == thread && it.author_kind == "system");
        (failed.count() == count).then_some(())
    })
    .await;
}

/// Whether the model of a Code run got these words.
fn worked_on(shop: &Shop, words: &str) -> bool {
    let sent = shop.model.requests().into_iter();
    sent.map(|it| it["messages"].to_string())
        .any(|it| it.contains("You are another thread.") && it.contains(words))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_of_the_main_conversation_changes_nothing_about_a_run() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let calls = [makes("a.txt", "a"), runs("echo swordfish")];
    let task = create(&host, &project, "Alone", None, &calls).await;
    let begun = host.manage(&task.id, task.revision, Action::Start).await;
    let thread = begun.unwrap().unwrap().thread;
    until("the run asks for its first tool", async || {
        let asks = host.snapshot().await.unwrap().pending_approvals;
        asks.iter().any(|ask| ask.thread_id == thread).then_some(())
    })
    .await;
    intrude(&host, &thread, "words-during").await;

    let report = end(&host, &task).await;
    assert_eq!(report.phase, Phase::Ended, "{report:?}");
    assert!(report.diff.contains("a.txt"), "{report:?}");
    let version = look(&host, &task).await.verdict.candidate;
    assert!(version.is_some());
    declined(&host, &thread, 1).await;

    intrude(&host, &thread, "words-after").await;
    declined(&host, &thread, 2).await;
    assert_eq!(inspect(&host, &task).await, report);
    assert_eq!(look(&host, &task).await.verdict.candidate, version);
    assert_eq!(shop.code.launches(), 1);
    assert!(worked_on(&shop, "swordfish"));
    assert!(!worked_on(&shop, "words-"));
    // It hears that these turns came to nothing, and nothing of what the run did.
    let news = until("the main conversation hears of both", async || {
        let sent = shop.model.requests().into_iter();
        sent.map(|it| it["messages"].to_string())
            .find(|it| it.matches("# News of your threads").count() == 2)
    })
    .await;
    assert!(
        !news.contains("swordfish") && !news.contains("a.txt"),
        "{news}"
    );
    host.shutdown().await;
}

/// The run fails before its launch, and its thread has another turn that waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_other_turn_takes_the_place_of_a_run_that_did_not_begin() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let task = create(&host, &project, "Alone", None, &[makes("a.txt", "a")]).await;
    // Once there is a copy, the next one who asks GitHub is the Device, right before the launch.
    let root = shop.root.display();
    shop.code.hook(&format!(
        "if [ ! -e '{root}/asked' ] && [ -n \"$(ls '{root}/state/worktrees' 2>/dev/null)\" ]; then
            touch '{root}/asked'
            while [ ! -e '{root}/go' ] && [ -d '{root}' ]; do sleep 0.05; done
            exit 1
        fi"
    ));
    let begun = host.manage(&task.id, task.revision, Action::Start).await;
    let thread = begun.unwrap().unwrap().thread;
    until("the Device asks GitHub", async || {
        shop.root.join("asked").exists().then_some(())
    })
    .await;
    intrude(&host, &thread, "words-instead").await;
    write(&shop.root.join("go"), "");

    declined(&host, &thread, 2).await;
    let report = end(&host, &task).await;
    assert_eq!(report.phase, Phase::Failed, "{report:?}");
    assert_eq!(shop.code.launches(), 0);
    assert!(!worked_on(&shop, "words-instead"));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_wants_another_turn_makes_no_version() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let more = json!({"continue_thread": {"request": "The rest"}});
    let calls = [makes("a.txt", "a"), call(SUBMIT, more)];
    let task = create(&host, &project, "Halves", None, &calls).await;
    let report = attempt(&host, &task, Action::Start).await;
    assert_eq!(report.phase, Phase::Failed, "{report:?}");
    assert_eq!(shop.code.launches(), 1);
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
    assert_eq!(host.active_code_tasks().await.unwrap(), []);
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
    newer["format"] = json!(9);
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
        assert_eq!(host.active_code_tasks().await.unwrap(), []);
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
    let place = vec![(task.id.clone(), task.revision, generation)];
    let report = until("the run is over", async || {
        let held = host.active_code_tasks().await.unwrap();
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
    assert_eq!(host.active_code_tasks().await.unwrap(), []);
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

    // Another version of Boki adds to the record while a check runs.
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
    assert!(work.unkept.unwrap().contains("Another version of Boki"));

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
        shop.crash(&task, None, || here.exists()).await;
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
    shop.crash(&task, Some(&a), || pid.exists()).await;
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
    shop.crash(&task, Some(&candidate), || marker.exists())
        .await;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_tasks_work_at_the_same_time_and_a_third_has_to_wait() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let mut tasks = vec![];
    for name in ["a", "b", "c"] {
        let calls = [makes(&format!("{name}.txt"), name)];
        tasks.push(create(&host, &project, name, None, &calls).await);
    }
    let [a, b, c] = &tasks[..] else {
        unreachable!()
    };
    let start = async |task: &TaskDone| host.manage(&task.id, task.revision, Action::Start).await;
    let mut places = vec![];
    for task in [a, b] {
        assert!(look(&host, task).await.automatic.has_room);
        let run = start(task).await.unwrap().unwrap();
        places.push((task.id.clone(), task.revision, run.generation));
    }
    until("both ask", async || {
        let asks = host.snapshot().await.unwrap().pending_approvals;
        (asks.len() == 2).then_some(())
    })
    .await;
    let mut active = host.active_code_tasks().await.unwrap();
    active.sort();
    places.sort();
    assert_eq!(active, places);
    assert!(refused(start(c).await).contains("No other agent"));
    assert!(!look(&host, c).await.automatic.has_room);

    // The end of one is not the end of the other, and makes room.
    let stop = Action::Stop(inspect(&host, a).await.generation);
    host.manage(&a.id, a.revision, stop).await.unwrap();
    until("it has stopped", async || {
        (inspect(&host, a).await.phase == Phase::Stopped).then_some(())
    })
    .await;
    assert_eq!(inspect(&host, b).await.phase, Phase::Running);
    start(c).await.unwrap();
    for (task, own, other) in [(b, "b.txt", "c.txt"), (c, "c.txt", "b.txt")] {
        let run = end(&host, task).await;
        assert_eq!(run.phase, Phase::Ended, "{run:?}");
        let made = look(&host, task).await.verdict.candidate.unwrap();
        let files = git(&shop.repo, &["ls-tree", "--name-only", &made.commit]);
        let files: Vec<_> = files.lines().collect();
        assert!(files.contains(&own) && !files.contains(&other), "{files:?}");
    }
    assert_eq!(host.active_code_tasks().await.unwrap(), []);
    host.shutdown().await;
}
