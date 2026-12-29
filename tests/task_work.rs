//! From the run of an agent to a version that its project has checked, at the boundary of the Host:
//! the real Device and Worker, real repositories, and stand-ins for `hc`, GitHub and the model.
#![cfg(target_os = "macos")]

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use boki_app::managed::{Action, Phase, WorkAction};
use boki_app::tasks::{
    By, Check, CheckGap, Missing, Outcome, Rules, Stage, TaskAction, TaskDone, TaskError,
    TaskQuery, Worth,
};
use byok_store::SqliteStore;
use byok_store::runs::write_rows;
use common::shop::*;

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
    let rules = vec![check("good", &good), check("bad", "echo passed; exit 3")];
    set(&host, &project, 0, rules.clone()).await;
    let before = shop.worktrees();
    let work = checked(&host, &task, &a).await;
    let found = results(&work);
    assert_eq!(
        (found["good"].0, found["bad"].0),
        (Outcome::Passed, Outcome::Failed)
    );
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
    let slow = Check {
        limit_s: 1,
        ..check("slow", &format!("{}; wait", stays("slow")))
    };
    let rules = vec![
        check("changes", &format!("echo 9 >price.txt; {}", stays("left"))),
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
    until("the check is over", async || {
        let record = shop.evidence().record(&task.id).await.unwrap();
        record.evidence().next().map(|_| ())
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
