//! Putting a version on the commit that its target has moved to, at the boundary of the Host: real
//! repositories, a script in front of `git`, and stand-ins for `hc`, GitHub and the model.
#![cfg(target_os = "macos")]

mod common;

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use boki_app::bridge::PersonalHostBridge;
use boki_app::delivery::Keep;
use boki_app::managed::{Action, Leftover, OnNewBase, Phase, Screenshot, Work, WorkAction};
use boki_app::tasks::{
    By, Candidate, Consent, Entry, Lapse, Missing, Origin, ReviewProfile, Reviews, Rules, Sender,
    Stage, Step, StoredRules, TaskAction, TaskDone, TaskError, TaskQuery, TaskView, Worth,
};
use byok_store::SqliteStore;
use byok_store::runs::{Place, RowChange, RunStore as _, write_rows};
use common::shop::*;
use image::{DynamicImage, ImageFormat};
use serde_json::{Value, json};

/// Thirty lines, so that two tasks can change the file in different places.
fn list() -> String {
    (1..=30).map(|n| format!("line {n}\n")).collect()
}

/// Changes the last but one line.
const EDIT: &str = "sed -i '' 's/^line 29$/twenty-nine/' list.txt";

struct Bench {
    shop: Shop,
    host: std::sync::Arc<PersonalHostBridge>,
    project: String,
}

impl Bench {
    /// One check, and as many reviews as the test wants.
    async fn new(reviews: u8, carry: bool) -> Self {
        Self::of(Shop::new().await, reviews, carry).await
    }

    async fn of(shop: Shop, reviews: u8, carry: bool) -> Self {
        shop.stand_before_git();
        write(&shop.repo.join("list.txt"), &list());
        shop.code.set_sha(&commit(&shop.repo, "list"));
        let host = shop.open().await;
        let project = shop.project(&host).await;
        let stage = Self {
            shop,
            host,
            project,
        };
        stage.rules(0, reviews, carry).await;
        stage
    }

    async fn rules(&self, revision: u64, reviews: u8, carry_reviews: bool) {
        let reviews = match reviews {
            0 => Reviews::Waived {
                ground: "Only a test".into(),
            },
            count => Reviews::Needed {
                count,
                other_model: false,
            },
        };
        let rules = Rules {
            checks: vec![check("ok", "test -f list.txt || test -f items.txt")],
            reviews: Some(reviews),
            carry_reviews,
            local_delivery: vec!["main".into()],
            ..Rules::default()
        };
        let action = TaskAction::Rules {
            project: self.project.clone(),
            revision,
            rules,
        };
        let request = format!("rules-{revision}");
        command(&self.host, &request, action).await.unwrap();
    }

    /// A task whose version has passed its checks.
    async fn ready(&self, title: &str, line: &str) -> TaskDone {
        let calls = [runs(line)];
        let task = create(&self.host, &self.project, title, Some("main"), &calls).await;
        let made = version(&self.host, &task, Action::Start).await;
        checked(&self.host, &task, &made).await;
        task
    }

    async fn look(&self, task: &TaskDone) -> Work {
        look(&self.host, task).await
    }

    async fn passes(&self, task: &TaskDone) -> Work {
        self.shop.model.say_after(4096, PASS);
        ask(&self.host, task, &now(&self.look(task).await))
            .await
            .unwrap();
        over(&self.host, task).await
    }

    async fn check(&self, task: &TaskDone) -> Work {
        checked(&self.host, task, &now(&self.look(task).await)).await
    }

    async fn rebase(&self, task: &TaskDone, of: &Candidate) -> Result<Work, TaskError> {
        let candidate = of.id.clone();
        let action = WorkAction::Rebase { candidate };
        self.host.work(&task.id, action).await
    }

    async fn press(&self, task: &TaskDone, action: WorkAction) -> Work {
        self.host.work(&task.id, action).await.unwrap()
    }

    /// The user changes a file and commits it on `main`.
    fn move_on(&self, change: impl FnOnce(&Path)) -> String {
        change(&self.shop.repo);
        commit(&self.shop.repo, "by hand")
    }

    fn show(&self, what: &str) -> String {
        git(&self.shop.repo, &["show", what])
    }

    /// All that Boki must not touch, and what it keeps.
    fn everything(&self) -> [String; 4] {
        let repo = &self.shop.repo;
        [
            git(repo, &["for-each-ref"]),
            git(repo, &["status", "--porcelain", "--ignored"]),
            git(repo, &["ls-files", "--stage"]),
            git(repo, &["symbolic-ref", "HEAD"]),
        ]
    }

    async fn board(&self) -> TaskView {
        let query = TaskQuery {
            limit: 10,
            ..TaskQuery::default()
        };
        self.host.tasks(query).await.unwrap()
    }

    fn store(&self) -> SqliteStore {
        SqliteStore::open(&self.shop.root.join("state/host/byok.sqlite")).unwrap()
    }

    async fn row(&self, area: &str, key: &str) -> Value {
        let row = self.store().load_row(&tenant(), area, key).await.unwrap();
        serde_json::from_str(&row.unwrap().value).unwrap()
    }

    /// Boki is closed and opened.
    async fn again(self) -> Self {
        let Self {
            shop,
            host,
            project,
        } = self;
        host.shutdown().await;
        drop(host);
        let host = shop.open().await;
        Self {
            shop,
            host,
            project,
        }
    }

    async fn end(self) {
        self.host.shutdown().await;
    }
}

fn now(work: &Work) -> Candidate {
    work.verdict.candidate.clone().unwrap()
}

fn fits(work: &Work) -> (bool, usize) {
    match &work.on_new_base {
        Some(OnNewBase::Fits { same, reviews }) => (*same, *reviews),
        other => panic!("{other:?}"),
    }
}

fn cant(work: &Work) -> &str {
    match &work.on_new_base {
        Some(OnNewBase::Cant(why)) => why,
        other => panic!("{other:?}"),
    }
}

fn versions(work: &Work) -> usize {
    work.basis.record.candidates().count()
}

/// Of the first line, which no context of [`EDIT`] reaches.
fn first_line(repo: &Path) {
    write(
        &repo.join("list.txt"),
        &list().replacen("line 1\n", "one\n", 1),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_second_of_two_tasks_is_merged_without_being_done_again() {
    let stage = Bench::new(0, false).await;
    let shop = &stage.shop;
    let first = stage
        .ready(
            "First",
            "sed -i '' 's/^line 1$/one/' list.txt; echo a >a.txt",
        )
        .await;
    let second = stage.ready("Second", EDIT).await;
    let copy = PathBuf::from(inspect(&stage.host, &second).await.checkout);
    // The second one is accepted already.
    let work = stage.look(&second).await;
    let old = now(&work);
    assert_eq!(work.on_new_base, None);
    stage.press(&second, accept(&work, "early", None)).await;
    let work = stage.look(&first).await;
    stage.press(&first, accept_and_merge(&work, 1)).await;
    let base = shop.tip();
    assert_eq!(base, now(&work).commit);

    let work = stage.look(&second).await;
    let moved = Missing::TargetMoved { to: base.clone() };
    assert!(work.verdict.missing.contains(&moved));
    assert_eq!(fits(&work), (true, 0));
    let (asked, before) = (shop.model.requests().len(), stage.everything());
    // Two windows at the same time, and one that is late.
    let (one, two) = tokio::join!(stage.rebase(&second, &old), stage.rebase(&second, &old));
    let (one, two) = (one.unwrap(), two.unwrap());
    stage.rebase(&second, &old).await.unwrap();
    let work = stage.look(&second).await;
    let new = now(&work);
    assert_eq!((now(&one), now(&two)), (new.clone(), new.clone()));
    assert_eq!(versions(&work), 2);
    assert_eq!(shop.model.requests().len(), asked);
    assert_eq!(work.on_new_base, None);
    let of = old.id.clone();
    assert_eq!(new.origin, Origin::Rebase { of, carried: None });
    assert_eq!(new.implementers, [By::Boki]);
    let parents = git(&shop.repo, &["log", "-1", "--format=%P %s", &new.commit]);
    assert_eq!(parents, format!("{base} Second"));
    assert!(work.rebased.as_ref().unwrap().contains("+twenty-nine"));
    assert!(!work.rebased.as_ref().unwrap().contains("+one"));
    // One ref more, and nothing else is another.
    let mut after = stage.everything();
    let kept = format!("refs/boki/candidates/{}/{}", second.id, new.commit);
    let refs = after[0].lines().filter(|line| !line.ends_with(&kept));
    after[0] = refs.collect::<Vec<_>>().join("\n");
    assert_eq!(after, before);

    // Nothing that was said about the old one counts.
    let lapsed = work.verdict.accepted.as_ref().unwrap().lapsed;
    assert_eq!(lapsed, Some(Lapse::OtherCandidate));
    assert_eq!(work.verdict.stage, Stage::Verifying);
    let work = stage.check(&second).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    let done = stage.press(&second, accept_and_merge(&work, 2)).await;
    assert_eq!(
        (done.verdict.stage, shop.tip()),
        (Stage::Finished, new.commit)
    );
    let both = list()
        .replacen("line 1\n", "one\n", 1)
        .replace("line 29", "twenty-nine");
    assert_eq!(
        fs::read_to_string(shop.repo.join("list.txt")).unwrap(),
        both
    );
    assert_eq!(git(&shop.repo, &["status", "--porcelain"]), "");
    // The copy has the old base, and is not needed any more.
    assert_eq!(left_of(&stage.host, &second).await, Leftover::Removed);
    assert!(!copy.exists());
    let log = fs::read_to_string(shop.root.join("log")).unwrap();
    assert!(!log.contains("push"));
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_copy_still_has_keeps_it_after_a_new_base_too() {
    let stage = Bench::new(0, false).await;
    let ignored = "mkdir ignored; echo key >ignored/key";
    let staged = "echo a >d.txt; git add d.txt; echo b >d.txt";
    for (n, line, keep) in [
        (1, ignored, Keep::Ignored),
        (2, staged, Keep::NotInCandidate),
    ] {
        let line = format!("echo {n} >{n}.txt; {line}");
        let task = stage.ready(&format!("Task-{n}"), &line).await;
        stage.move_on(|repo| write(&repo.join("other.txt"), &format!("{n}\n")));
        let old = now(&stage.look(&task).await);
        stage.rebase(&task, &old).await.unwrap();
        let work = stage.check(&task).await;
        stage.press(&task, accept_and_merge(&work, n)).await;
        match left_of(&stage.host, &task).await {
            Leftover::Kept { reasons, .. } => assert_eq!(reasons, [keep]),
            other => panic!("{line}: {other:?}"),
        }
    }
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_that_passed_its_review_is_never_blocked_by_new_bases() {
    let stage = Bench::new(1, false).await;
    let task = stage.ready("Task", EDIT).await;
    let mut work = stage.passes(&task).await;
    for n in 1..=2 {
        assert_eq!(work.verdict.stage, Stage::ToAccept);
        stage.move_on(|repo| write(&repo.join("other.txt"), &format!("{n}\n")));
        // The change is the same, but nobody has said that this is enough.
        let old = now(&work);
        assert_eq!(fits(&stage.look(&task).await), (true, 0));
        stage.rebase(&task, &old).await.unwrap();
        work = stage.check(&task).await;
        assert_eq!(work.verdict.stage, Stage::InReview);
        work = stage.passes(&task).await;
        assert_eq!(work.verdict.round, Some(1));
    }
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    // Everyone read all of it.
    assert_eq!(stage.shop.model.questions().len(), 3);
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_allowed_review_goes_on_counting_only_for_exactly_the_same_patch() {
    let stage = Bench::new(1, true).await;
    let shop = &stage.shop;
    // Settings that would hide a difference, or show one that isn't there.
    for (name, value) in [
        ("diff.context", "0"),
        ("diff.noprefix", "true"),
        ("diff.external", "true"),
        ("core.whitespace", "-trailing-space"),
    ] {
        git(&shop.repo, &["config", name, value]);
    }
    let task = stage.ready("Task", EDIT).await;
    let work = stage.passes(&task).await;
    let one = now(&work);
    let reviewed = reviews(&work).len();

    stage.move_on(first_line);
    assert_eq!(fits(&stage.look(&task).await), (true, 1));
    let work = stage.rebase(&task, &one).await.unwrap();
    let two = now(&work);
    assert_eq!(two.carried().len(), 1);
    // The first reviewer still said it about the first version.
    let (_, said, worth) = reviews(&work).pop().unwrap();
    assert_eq!((&said.candidate, worth), (&one.id, Worth::Counts));
    assert_eq!(work.verdict.stage, Stage::Verifying);
    let work = stage.check(&task).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    assert_eq!(reviews(&work).len(), reviewed);
    assert_eq!(shop.model.questions().len(), 1);

    // Only a space in the lines around it is another, which the usual comparison leaves out.
    stage.move_on(|repo| {
        let spaced = list()
            .replacen("line 1\n", "one\n", 1)
            .replace("line 27\n", "line  27\n");
        write(&repo.join("list.txt"), &spaced);
    });
    assert_eq!(fits(&stage.look(&task).await), (false, 0));
    let work = stage.rebase(&task, &two).await.unwrap();
    assert_eq!(now(&work).carried(), [""; 0]);
    let work = stage.check(&task).await;
    assert_eq!(work.verdict.stage, Stage::InReview);
    let work = stage.passes(&task).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_second_round_on_a_new_base_reads_nothing_of_others() {
    let stage = Bench::new(1, false).await;
    let task = stage
        .ready("Task", &format!("{EDIT}; echo a >>a.txt"))
        .await;
    let one = now(&stage.look(&task).await);
    stage
        .shop
        .model
        .say(says("block", &[finding(true, "Too short")]));
    ask(&stage.host, &task, &one).await.unwrap();
    over(&stage.host, &task).await;
    send_back(&stage.host, &task, "back", "").await;
    let again = Action::Retry(inspect(&stage.host, &task).await.generation);
    let two = version(&stage.host, &task, again).await;
    stage.move_on(|repo| write(&repo.join("other.txt"), "work of others\n"));
    stage.rebase(&task, &two).await.unwrap();
    stage.check(&task).await;
    let work = stage.passes(&task).await;
    // It is still the round after the finding, and the reviewer looks at that.
    assert_eq!(
        (work.verdict.stage, work.verdict.round),
        (Stage::ToAccept, Some(2))
    );
    let asked = stage.shop.model.questions().pop().unwrap().to_string();
    assert!(asked.contains("Too short") && asked.contains("+twenty-nine"));
    assert!(!asked.contains("work of others"), "{asked}");
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whoever_read_it_on_the_old_base_is_not_the_second_reviewer() {
    let stage = Bench::new(2, true).await;
    let task = stage.ready("Task", EDIT).await;
    let one = now(&stage.look(&task).await);
    stage.shop.model.say_after(4096, PASS);
    stage.shop.model.say("It looks good to me.");
    ask(&stage.host, &task, &one).await.unwrap();
    over(&stage.host, &task).await;
    stage.move_on(first_line);
    let two = now(&stage.rebase(&task, &one).await.unwrap());
    assert_eq!(two.carried().len(), 1);
    stage.check(&task).await;
    let work = stage.passes(&task).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn beside_a_carried_review_only_the_service_of_the_other_seat_is_asked() {
    let stage = Bench::of(Shop::reporting(Some("served-a")).await, 2, true).await;
    let services = [
        common::model::Model::default(),
        common::model::Model::default(),
    ];
    let mut review_profiles = vec![];
    let names = [("review-b", "served-b"), ("review-c", "served-c")];
    for (service, (name, served)) in services.iter().zip(names) {
        let url = service.serve_reporting(Some(served)).await;
        let host = &stage.host;
        host.save_provider(name, "openai-chat", &url, "alias", KEY)
            .unwrap();
        let known = host.providers().list().unwrap().into_iter().flatten();
        let profile = { known }.find(|it| it.binding.profile_ref.as_str() == name);
        review_profiles.push(ReviewProfile {
            name: name.into(),
            hash: profile.unwrap().binding.profile_hash.as_str().into(),
        });
    }
    let rules = stage.host.project_rules(&stage.project).await.unwrap();
    let rules = Rules {
        reviews: Some(Reviews::Needed {
            count: 2,
            other_model: true,
        }),
        review_profiles,
        ..rules.get().unwrap().clone()
    };
    let action = TaskAction::Rules {
        project: stage.project.clone(),
        revision: 1,
        rules,
    };
    command(&stage.host, "services", action).await.unwrap();

    let task = stage.ready("Task", EDIT).await;
    let one = now(&stage.look(&task).await);
    let [first, second] = &services;
    first.say_after(4096, PASS);
    second.say("It looks good to me.");
    ask(&stage.host, &task, &one).await.unwrap();
    over(&stage.host, &task).await;
    stage.move_on(first_line);
    let two = now(&stage.rebase(&task, &one).await.unwrap());
    assert_eq!(two.carried().len(), 1);
    stage.check(&task).await;
    second.say_after(4096, PASS);
    ask(&stage.host, &task, &two).await.unwrap();
    let work = over(&stage.host, &task).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    let asked = services.each_ref().map(|it| it.questions().len());
    assert_eq!(asked, [1, 2]);
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_that_come_after_the_new_base_stay_with_the_old_one() {
    let stage = Bench::new(2, true).await;
    let task = stage.ready("Task", EDIT).await;
    let one = now(&stage.look(&task).await);
    ask(&stage.host, &task, &one).await.unwrap();
    asked(&stage.shop, 2).await;
    stage.move_on(first_line);
    let two = now(&stage.rebase(&task, &one).await.unwrap());
    let work = stage.check(&task).await;
    let reviewing = work.reviewing.unwrap();
    assert_eq!((reviewing.candidate, reviewing.reading.len()), (one.id, 2));
    // There is one place for reviewers.
    refused(ask(&stage.host, &task, &two).await);

    for _ in 0..2 {
        stage.shop.model.say_after(4096, PASS);
    }
    let work = over(&stage.host, &task).await;
    assert_eq!(now(&work), two);
    assert_eq!(two.carried(), [""; 0]);
    let worths = reviews(&work).into_iter().map(|(.., worth)| worth);
    assert_eq!(worths.collect::<Vec<_>>(), [Worth::OtherBase; 2]);
    assert_eq!(work.verdict.stage, Stage::InReview);

    stage.shop.model.say_after(4096, PASS);
    let work = stage.passes(&task).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_screenshot_shows_only_the_version_that_it_was_made_of() {
    let stage = Bench::new(1, true).await;
    let task = stage.ready("Task", EDIT).await;
    let work = stage.passes(&task).await;
    let one = now(&work);
    let mut picture = Cursor::new(vec![]);
    let made = DynamicImage::new_luma8(2, 1).write_to(&mut picture, ImageFormat::Png);
    made.unwrap();
    let attach = WorkAction::AttachScreenshot {
        request: "picture".into(),
        candidate: one.id.clone(),
        seen: work.seen(),
        picture: Screenshot::from_bytes(picture.into_inner()).unwrap(),
    };
    stage.press(&task, attach).await;
    let shot = async |id| stage.host.screenshot(&task.id, id, false).await.unwrap();
    assert_eq!(shot(None).await.unwrap().commit, one.commit);

    stage.move_on(first_line);
    let two = now(&stage.rebase(&task, &one).await.unwrap());
    // The review goes on counting for the same patch. How it looks there nobody has seen.
    assert_eq!(two.carried().len(), 1);
    assert!(shot(None).await.is_none());
    assert_eq!(shot(Some("picture")).await.unwrap().commit, one.commit);
    let work = stage.check(&task).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_conflict_changes_nothing_and_the_next_run_goes_on_from_there() {
    let stage = Bench::new(0, false).await;
    let shop = &stage.shop;
    let task = stage.ready("Task", &format!("{EDIT}; echo a >a.txt")).await;
    let old = now(&stage.look(&task).await);
    let base = stage.move_on(|repo| {
        write(
            &repo.join("list.txt"),
            &list().replace("line 29", "another"),
        );
    });
    let before = stage.everything();
    let work = stage.look(&task).await;
    let conflict = OnNewBase::Conflict {
        files: vec!["list.txt".into()],
        file_count: 1,
        program: false,
    };
    assert_eq!(work.on_new_base, Some(conflict));
    // The attributes of the user would keep both sides.
    let attributes = shop.root.join("attributes");
    write(&attributes, "*.txt merge=union\n");
    let attributes = attributes.to_str().unwrap();
    git(&shop.repo, &["config", "core.attributesFile", attributes]);
    let why = refused(stage.rebase(&task, &old).await);
    // What is said elsewhere has no name of a file.
    assert!(!why.contains("list"), "{why}");
    assert_eq!(stage.everything(), before);
    assert_eq!(versions(&stage.look(&task).await), 1);

    send_back(&stage.host, &task, "back", "").await;
    let again = Action::Retry(inspect(&stage.host, &task).await.generation);
    let made = version(&stage.host, &task, again).await;
    assert_eq!(made.base, base);
    let told = prompt(&shop.model);
    assert!(told.contains("+twenty-nine"), "{told}");
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_program_of_the_project_runs_and_no_setting_changes_the_result() {
    let stage = Bench::new(0, false).await;
    let (shop, repo) = (&stage.shop, &stage.shop.repo);
    let task = stage.ready("Task", EDIT).await;
    let old = now(&stage.look(&task).await);
    let ran = shop.root.join("ran");
    let run = format!("touch {}; exit 0", ran.display());
    git(repo, &["config", "merge.mine.driver", &run]);
    git(repo, &["config", "merge.default", "mine"]);
    let hook = repo.join(".git/hooks/reference-transaction");
    write(&hook, &format!("#!/bin/sh\n{run}\n"));
    git(repo, &["config", "core.hooksPath", "/dev/null"]);
    fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    // A program of the project would take either side without a word.
    stage.move_on(|repo| {
        first_line(repo);
        write(&repo.join(".gitattributes"), "*.txt merge=mine\n");
    });
    git(repo, &["config", "--unset", "core.hooksPath"]);
    // As when it is ended while a program merges.
    let left = r#"case "$*" in *merge-tree*) : >.merge_file_left;; esac"#;
    shop.around("after", left);
    let work = stage.look(&task).await;
    let conflict = OnNewBase::Conflict {
        files: vec!["list.txt".into()],
        file_count: 1,
        program: true,
    };
    assert_eq!(work.on_new_base, Some(conflict));
    refused(stage.rebase(&task, &old).await);
    assert!(!ran.exists());
    assert!(repo.join(".git/.merge_file_left").exists());
    assert_eq!(git(repo, &["status", "--porcelain", "--ignored"]), "");
    shop.calm();

    // Without it the change follows the file to its new name, whatever the settings say.
    for (name, value) in [
        ("merge.renames", "false"),
        ("merge.renameLimit", "1"),
        ("merge.renormalize", "true"),
    ] {
        git(repo, &["config", name, value]);
    }
    git(repo, &["config", "core.hooksPath", "/dev/null"]);
    stage.move_on(|repo| {
        fs::remove_file(repo.join(".gitattributes")).unwrap();
        fs::rename(repo.join("list.txt"), repo.join("items.txt")).unwrap();
    });
    git(repo, &["config", "--unset", "core.hooksPath"]);
    // Nor does what the user has not committed.
    write(&repo.join(".gitattributes"), "*.txt merge=binary\n");
    let work = stage.rebase(&task, &old).await.unwrap();
    let items = stage.show(&format!("{}:items.txt", now(&work).commit));
    assert!(items.starts_with("one\n") && items.contains("twenty-nine"));
    assert!(!ran.exists());
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_boki_cannot_do_right_is_refused_with_its_reason() {
    let stage = Bench::new(0, false).await;
    let (shop, repo) = (&stage.shop, &stage.shop.repo);
    let line = format!("{EDIT}; echo a >Foo.txt; chmod +x price.txt");
    let task = stage.ready("Task", &line).await;
    let old = now(&stage.look(&task).await);
    let start = shop.tip();
    let back = || git(repo, &["reset", "-q", "--hard", &start]);

    stage.move_on(|repo| write(&repo.join("other.txt"), "1\n"));
    shop.around("before", r#"case "$*" in *merge-tree*) exit 129;; esac"#);
    let why = "Boki needs Git 2.41 or newer to put this change on the new base.";
    assert_eq!(cant(&stage.look(&task).await), why);
    assert_eq!(refused(stage.rebase(&task, &old).await), why);
    shop.calm();
    back();

    // On this disk it would be the same file.
    git(repo, &["config", "core.ignorecase", "true"]);
    stage.move_on(|repo| write(&repo.join("foo.txt"), "b\n"));
    let why = "On the new base two files would have names that differ only by case, and this disk \
               can’t keep both.";
    assert_eq!(cant(&stage.look(&task).await), why);
    assert_eq!(refused(stage.rebase(&task, &old).await), why);
    back();

    // The new base says that the file needs a filter.
    stage.move_on(|repo| write(&repo.join(".gitattributes"), "list.txt filter=lfs\n"));
    let why = "A changed file needs a filter such as Git LFS, which Boki doesn’t run.";
    assert_eq!(cant(&stage.look(&task).await), why);
    assert_eq!(refused(stage.rebase(&task, &old).await), why);
    back();

    // Someone made the same change there.
    git(repo, &["commit", "-q", "--allow-empty", "-m", "other"]);
    git(repo, &["cherry-pick", &old.commit]);
    let why = "The delivery branch already has everything that this version changes.";
    let there = stage.look(&task).await.on_new_base;
    assert_eq!(there, Some(OnNewBase::There));
    assert_eq!(refused(stage.rebase(&task, &old).await), why);
    back();

    // Git always follows this file, which no version has.
    stage.move_on(|repo| write(&repo.join("other.txt"), "1\n"));
    let own = repo.join(".git/info/attributes");
    fs::create_dir_all(own.parent().unwrap()).unwrap();
    write(&own, "*.txt merge=union\n");
    let why = refused(stage.rebase(&task, &old).await);
    assert_eq!(cant(&stage.look(&task).await), why);
    assert!(why.contains(".git/info/attributes"), "{why}");
    fs::remove_file(own).unwrap();
    back();

    // Only GitHub has moved. The local branch is where the version is, so there is no new base.
    shop.code.set_sha(&"9".repeat(40));
    let before = stage.look(&task).await;
    assert_eq!(before.on_new_base, None);
    assert!(!before.verdict.allows(Step::Rebase));
    refused(stage.rebase(&task, &old).await);
    let after = stage.look(&task).await;
    assert_eq!(
        (versions(&after), now(&after)),
        (versions(&before), old.clone())
    );

    // As for a start, the branch has to have what GitHub has.
    stage.move_on(|repo| write(&repo.join("other.txt"), "1\n"));
    let why = refused(stage.rebase(&task, &old).await);
    assert!(why.contains("behind GitHub"), "{why}");
    shop.code.set_sha(&start);

    // A submodule of the new base stays as it is there, and so does what a file may do.
    let other = shop.tip();
    let gitlink = format!("160000,{other},vendor");
    git(repo, &["update-index", "--add", "--cacheinfo", &gitlink]);
    git(repo, &["commit", "-q", "-m", "vendor"]);
    let work = stage.rebase(&task, &old).await.unwrap();
    let tree = ["ls-tree", &now(&work).commit, "vendor", "price.txt"];
    let tree = git(repo, &tree);
    assert!(tree.contains(&format!("160000 commit {other}")), "{tree}");
    assert!(tree.contains("100755 blob"), "{tree}");
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn work_that_goes_nowhere_stays_where_it_was_made() {
    let stage = Bench::new(0, false).await;
    let calls = [runs(EDIT)];
    let task = create(&stage.host, &stage.project, "Task", None, &calls).await;
    let made = version(&stage.host, &task, Action::Start).await;
    let tip = stage.move_on(first_line);
    stage.shop.code.set_sha(&tip);
    let work = stage.look(&task).await;
    assert!(!work.verdict.allows(Step::Rebase));
    assert_eq!(work.on_new_base, None);
    refused(stage.rebase(&task, &made).await);
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_a_new_base_the_next_attempt_goes_on_from_there() {
    let stage = Bench::new(0, false).await;
    let task = stage.ready("Task", "echo more >>a.txt").await;
    let base = stage.move_on(first_line);
    let old = now(&stage.look(&task).await);
    let new = now(&stage.rebase(&task, &old).await.unwrap());
    send_back(&stage.host, &task, "back", "More").await;
    let again = Action::Retry(inspect(&stage.host, &task).await.generation);
    let made = version(&stage.host, &task, again).await;
    let told = prompt(&stage.shop.model);
    assert!(
        told.contains("Its changes are in the checkout already."),
        "{told}"
    );
    assert!(told.contains("The user sent it back: More"), "{told}");
    assert_eq!((&made.base, &made.origin), (&base, &Origin::Run));
    assert_eq!(stage.show(&format!("{}:a.txt", made.commit)), "more\nmore");
    assert_ne!(made.commit, new.commit);

    // Its copy goes too, after one more base.
    stage.check(&task).await;
    stage.move_on(|repo| write(&repo.join("other.txt"), "1\n"));
    stage.rebase(&task, &made).await.unwrap();
    let work = stage.check(&task).await;
    stage.press(&task, accept_and_merge(&work, 1)).await;
    assert_eq!(left_of(&stage.host, &task).await, Leftover::Removed);
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_was_sent_back_does_not_come_back_with_an_old_base() {
    // Whatever the review of the first version said.
    for blocked in [true, false] {
        let stage = Bench::new(1, true).await;
        let start = stage.shop.tip();
        let task = stage.ready("Task", EDIT).await;
        let work = if blocked {
            let findings = [finding(true, "Too short")];
            stage.shop.model.say_after(4096, says("block", &findings));
            let one = now(&stage.look(&task).await);
            ask(&stage.host, &task, &one).await.unwrap();
            over(&stage.host, &task).await
        } else {
            stage.passes(&task).await
        };
        let one = now(&work);
        send_back(&stage.host, &task, "back", "").await;
        // The next run brings the change over as it was, and then the branch is put back.
        stage.move_on(|repo| write(&repo.join("other.txt"), "1\n"));
        let again = Action::Retry(inspect(&stage.host, &task).await.generation);
        let two = version(&stage.host, &task, again).await;
        git(&stage.shop.repo, &["reset", "-q", "--hard", &start]);

        let same = "Nothing has changed since this was sent back.";
        assert_eq!(cant(&stage.look(&task).await), same);
        let before = stage.everything();
        let refused = stage.rebase(&task, &two).await;
        assert!(
            matches!(refused, Err(TaskError::Refused(why)) if why == same),
            "{refused:?}"
        );
        assert_eq!(stage.everything(), before);
        let work = stage.look(&task).await;
        assert_eq!((now(&work), versions(&work)), (two, 2));
        assert_ne!(now(&work).id, one.id);
        // The way on is another attempt.
        assert!(work.verdict.allows(Step::SendBack) && !work.verdict.allows(Step::Accept));
        stage.end().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_that_boki_sent_back_is_not_put_into_the_mouth_of_the_user() {
    let stage = Bench::new(0, false).await;
    let task = stage.ready("Task", "echo more >>a.txt").await;
    let work = stage.look(&task).await;
    let n = work.basis.record.revision() + 1;
    let store = SqliteStore::open(&stage.shop.root.join("state/host/byok.sqlite")).unwrap();
    let head = json!({"format": 4});
    let entry = json!({
        "format": 4, "request": "boki-1", "input": "", "at": 1,
        "entry": {
            "kind": "sent_back", "candidate": now(&work).id,
            "by": { "kind": "boki", "failed": [
                { "check": "ok", "evidence": "e", "errors": ["sha256:error"] },
            ] },
        },
    });
    put(&store, "boki.task_evidence_head", &task.id, &head, &[]).await;
    // The entries are in the order of their places.
    let row = RowChange {
        area: "boki.task_evidence".into(),
        key: format!("{}/{n}", task.id),
        body: entry.to_string(),
        places: vec![Place {
            index: "task".into(),
            group: task.id.clone(),
            at: n,
        }],
        ..RowChange::default()
    };
    write_rows(&store, &tenant(), vec![], vec![row])
        .await
        .unwrap();
    let again = Action::Retry(inspect(&stage.host, &task).await.generation);
    let report = attempt(&stage.host, &task, again).await;
    assert_eq!(report.phase, Phase::Ended, "{report:?}");
    let told = prompt(&stage.shop.model);
    assert!(told.contains("This continues earlier work"), "{told}");
    assert!(!told.contains("user sent it back"), "{told}");
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_of_another_version_of_boki_concerns_only_its_own_task() {
    const ENTRIES: &str = "boki.task_evidence";
    const HEADS: &str = "boki.task_evidence_head";
    const REVIEWS: &str = "boki.review_run";
    const CHECKS: &str = "boki.check_run";
    let mut stage = Bench::new(1, false).await;
    let one = stage.ready("One", EDIT).await;
    let other = stage.ready("Other", "echo b >b.txt").await;
    let work = stage.passes(&one).await;
    let version = now(&work).id;
    let again = Action::Retry(inspect(&stage.host, &one).await.generation);
    let seat = work.basis.record.rounds().next().unwrap().seats[0].clone();
    let input = format!("state/review-input/{}.json", seat.input);
    let input = stage.shop.root.join(input);
    assert!(input.exists());
    let review = stage.row(REVIEWS, &seat.id).await;
    let mut checks = work.basis.record.evidence();
    let ran = checks.find(|(_, it)| it.by == By::Boki).unwrap().0;
    let check = stage.row(CHECKS, ran).await;
    let mut kept = vec![];
    for n in 1..=work.basis.record.revision() {
        let key = format!("{}/{n}", one.id);
        kept.push((stage.row(ENTRIES, &key).await, key));
    }

    // One that no released build wrote, a newer one, and one that has not the shape of its number.
    for (format, whole) in [(2, true), (5, true), (4, false)] {
        let store = stage.store();
        let mut now = vec![];
        for (body, key) in &kept {
            let mut body = body.clone();
            body["format"] = json!(format);
            if !whole && body["entry"]["kind"] == "candidate" {
                body["entry"].as_object_mut().unwrap().remove("base");
            }
            put(&store, ENTRIES, key, &body, &[("task", &one.id)]).await;
            now.push((ENTRIES, key.clone(), body));
        }
        let head = json!({ "format": format });
        put(&store, HEADS, &one.id, &head, &[]).await;
        now.push((HEADS, one.id.clone(), head));
        // Boki broke off before the end of a review and of a check was on record.
        put(&store, REVIEWS, &seat.id, &review, &[("open", "")]).await;
        put(&store, CHECKS, ran, &check, &[("open", "")]).await;
        drop(store);
        stage = stage.again().await;

        let board = stage.board().await;
        assert_eq!(board.tasks.len(), 2);
        assert_eq!(board.other_runs, [one.id.as_str()]);
        let stages: Vec<_> = board.stages.keys().map(String::as_str).collect();
        assert_eq!(stages, [other.id.as_str()]);
        let work = stage.look(&one).await;
        assert!(work.verdict.missing.contains(&Missing::OtherBoki));
        assert_eq!(work.verdict.steps, []);
        let begun = stage.host.manage(&one.id, one.revision, again).await;
        assert!(matches!(begun, Err(TaskError::OtherBoki)), "{begun:?}");
        let back = WorkAction::SendBack {
            request: "back".into(),
            candidate: version.clone(),
            reason: String::new(),
            seen: work.seen(),
        };
        let back = stage.host.work(&one.id, back).await;
        assert!(matches!(back, Err(TaskError::OtherBoki)), "{back:?}");
        for (area, key, body) in now {
            assert_eq!(stage.row(area, &key).await, body, "{key}");
        }
        // Nobody can tell whether it was asked, so what it was given stays.
        let left = until("the start has looked at it", async || {
            let row = stage.row(REVIEWS, &seat.id).await;
            row["unkept"].is_object().then_some(row)
        });
        left.await;
        assert!(input.exists());
        // The check has proved nothing, and does not keep the project where it is.
        let root = stage.shop.repo.to_str().unwrap();
        let confirmed = stage.host.preview_project(root, None, None).await.unwrap();
        let rebind = TaskAction::Rebind {
            project: stage.project.clone(),
            revision: board.projects[0].revision,
            confirmed,
        };
        let request = format!("rebind-{format}");
        command(&stage.host, &request, rebind).await.unwrap();
    }
    let work = stage.passes(&other).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    let work = stage.press(&other, accept_and_merge(&work, 1)).await;
    assert_eq!(work.verdict.stage, Stage::Finished);
    stage.end().await;
}

/// The row of an entry as the Boki of this format wrote it. Only ids, digests and times are taken
/// from the present one.
fn as_written(format: u32, body: &Value) -> Value {
    let it = &body["entry"];
    let agent = |of: &Value| json!({ "kind": "agent", "id": of["id"], "run": of["run"], "model": of["model"] });
    let entry = match it["kind"].as_str().unwrap() {
        "candidate" => json!({
            "kind": "candidate", "id": it["id"],
            "repository": { "host": "github.com", "id": 42 },
            "base": it["base"], "commit": it["commit"], "target": it["target"],
            "implementers": [agent(&it["implementers"][0])], "limits": it["limits"],
        }),
        "asked" => {
            let seat = &it["seats"][0];
            json!({
                "kind": "asked", "candidate": it["candidate"], "since": null,
                "policy": it["policy"], "brief": it["brief"], "count": 1, "other_model": false,
                "seats": [{
                    "id": seat["id"], "reviewer": seat["reviewer"], "model": seat["model"],
                    "input": seat["input"],
                }],
            })
        }
        "evidence" => {
            let (fact, by) = match it["fact"]["kind"].as_str().unwrap() {
                "check" => {
                    let definition = &it["fact"]["definition"];
                    let fact = json!({
                        "kind": "check", "check": "ok", "definition": definition,
                        "outcome": "passed",
                    });
                    (fact, json!({ "kind": "boki" }))
                }
                _ => {
                    let mut fact = json!({
                        "kind": "review", "review": it["fact"]["review"],
                        "opinion": { "kind": "passes", "remarks": [] },
                    });
                    if format == 3 {
                        fact["full_input"] = json!(true);
                    }
                    (fact, agent(&it["by"]))
                }
            };
            json!({
                "kind": "evidence", "candidate": it["candidate"], "fact": fact, "by": by,
                "covers": it["covers"], "limits": it["limits"], "at": it["at"],
                "artifact": it["artifact"],
            })
        }
        "sent_back" => json!({
            "kind": "sent_back", "candidate": it["candidate"], "reason": "More",
            "by": { "kind": "user" },
        }),
        other => panic!("{other}"),
    };
    json!({
        "format": format, "request": body["request"], "input": body["input"], "at": body["at"],
        "entry": entry,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_an_earlier_boki_has_stored_goes_on() {
    const ENTRIES: &str = "boki.task_evidence";
    const HEADS: &str = "boki.task_evidence_head";
    const RULES: &str = "boki.project_policy";
    for format in [1, 3] {
        let stage = Bench::new(1, false).await;
        let task = stage.ready("Task", "echo more >>a.txt").await;
        send_back(&stage.host, &task, "back", "More").await;
        let again = Action::Retry(inspect(&stage.host, &task).await.generation);
        let made = version(&stage.host, &task, again).await;
        stage.check(&task).await;
        let before = stage.passes(&task).await;
        assert_eq!(before.verdict.stage, Stage::ToAccept);

        let mut rows = vec![];
        let mut add = |area: &str, key: String, revision, body: Value, places| {
            rows.push(RowChange {
                area: area.into(),
                key,
                expected: revision,
                body: body.to_string(),
                places,
                ..RowChange::default()
            });
        };
        let last = before.basis.record.revision();
        for n in 1..=last {
            let key = format!("{}/{n}", task.id);
            let body = as_written(format, &stage.row(ENTRIES, &key).await);
            let place = Place {
                index: "task".into(),
                group: task.id.clone(),
                at: n,
            };
            add(ENTRIES, key, Some(1), body, vec![place]);
        }
        // The head counts the entries, so what changes it brings one more.
        let picture = json!({
            "format": format, "request": "picture", "input": "", "at": 1,
            "entry": {
                "kind": "evidence", "candidate": made.id,
                "fact": { "kind": "screenshot" }, "by": { "kind": "boki" },
                "covers": "One page", "limits": "", "at": 1, "artifact": "run/1",
            },
        });
        let place = Place {
            index: "task".into(),
            group: task.id.clone(),
            at: last + 1,
        };
        let key = format!("{}/{}", task.id, last + 1);
        add(ENTRIES, key, None, picture, vec![place]);
        let head = json!({ "format": format });
        add(HEADS, task.id.clone(), Some(last), head, vec![]);
        let limit = &stage.row(RULES, &stage.project).await["checks"][0]["limit_s"];
        let mut rules = json!({
            "format": format,
            "checks": [{
                "name": "ok", "command": "test -f list.txt || test -f items.txt",
                "limit_s": limit,
            }],
            "reviews": { "kind": "needed", "count": 1, "other_model": false },
            "valid_ms": null,
        });
        if format == 3 {
            rules["local_delivery"] = json!(["main"]);
        }
        add(RULES, stage.project.clone(), Some(1), rules, vec![]);
        write_rows(&stage.store(), &tenant(), vec![], rows)
            .await
            .unwrap();

        let stage = stage.again().await;
        assert_eq!(stage.board().await.other_runs, [""; 0]);
        let work = stage.look(&task).await;
        assert_eq!((now(&work), &made.origin), (made.clone(), &Origin::Run));
        let mut entries = work.basis.record.entries.iter();
        let user = |entry: &Entry| matches!(entry, Entry::SentBack { reason, by: Sender::User, .. } if reason == "More");
        assert!(entries.any(|filed| user(&filed.entry)));
        let rules = work.basis.rules.get().unwrap();
        assert!(!rules.carry_reviews);
        // Nobody had said then where Boki may merge, or whether a reviewer had read everything.
        let allowed: &[&str] = if format == 1 { &[] } else { &["main"] };
        assert_eq!(rules.local_delivery, allowed);
        let (at, worth) = match format {
            1 => (Stage::InReview, Worth::CoverageUnknown),
            _ => (Stage::ToAccept, Worth::Counts),
        };
        let [(.., its)] = reviews(&work)[..] else {
            panic!("{work:#?}")
        };
        assert_eq!((work.verdict.stage, its), (at, worth));

        stage.rules(rules.revision, 1, false).await;
        stage.move_on(first_line);
        stage.rebase(&task, &made).await.unwrap();
        stage.check(&task).await;
        let work = stage.passes(&task).await;
        let work = stage.press(&task, accept_and_merge(&work, 1)).await;
        assert_eq!(work.verdict.stage, Stage::Finished);
        assert_eq!(stage.row(HEADS, &task.id).await, json!({ "format": 4 }));
        let first = stage.row(ENTRIES, &format!("{}/1", task.id)).await;
        assert_eq!(first["format"], json!(format));
        stage.end().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rules_that_only_another_boki_can_read_stay() {
    const RULES: &str = "boki.project_policy";
    let stage = Bench::new(0, false).await;
    let task = stage.ready("Task", EDIT).await;
    assert_eq!(stage.look(&task).await.verdict.stage, Stage::ToAccept);
    let mut body = stage.row(RULES, &stage.project).await;
    let set = async |request: &str, revision| {
        let action = TaskAction::Rules {
            project: stage.project.clone(),
            revision,
            rules: Rules::default(),
        };
        command(&stage.host, request, action).await
    };
    for format in [2, 4, 8] {
        body["format"] = json!(format);
        put(&stage.store(), RULES, &stage.project, &body, &[]).await;
        assert_eq!(stage.board().await.tasks.len(), 1);
        let rules = stage.host.project_rules(&stage.project).await.unwrap();
        assert_eq!(rules, StoredRules::Newer);
        let work = stage.look(&task).await;
        assert!(work.verdict.missing.contains(&Missing::NoPolicy));
        assert!(!work.verdict.allows(Step::Accept));
        // Nobody can have read them.
        let on = TaskAction::Automatic {
            project: stage.project.clone(),
            revision: 0,
            on: Some(Consent {
                project: work.basis.project.revision,
                rules: rules.revision(),
            }),
        };
        let on = command(&stage.host, &format!("on-{format}"), on).await;
        assert!(on.is_err(), "{on:?}");
        for revision in [0, 2] {
            let refused = set(&format!("set-{format}-{revision}"), revision).await;
            assert!(
                matches!(refused, Err(TaskError::NeedsNewerBoki)),
                "{refused:?}"
            );
        }
        assert_eq!(stage.row(RULES, &stage.project).await, body);
    }
    // The older ones that have no say about carrying reviews or pull requests, and the one now.
    for format in [5, 6, 7] {
        body["format"] = json!(format);
        let mut old = body.clone();
        if format == 5 {
            old.as_object_mut().unwrap().remove("carry_reviews");
        }
        put(&stage.store(), RULES, &stage.project, &old, &[]).await;
        assert_eq!(stage.look(&task).await.verdict.stage, Stage::ToAccept);
    }
    stage.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_that_moves_again_meanwhile_is_looked_at_again() {
    let stage = Bench::new(0, false).await;
    let (shop, repo) = (&stage.shop, &stage.shop.repo);
    let task = stage.ready("Task", EDIT).await;
    let old = now(&stage.look(&task).await);
    git(repo, &["branch", "later"]);
    stage.move_on(first_line);
    let other = "commit --allow-empty -q -m meanwhile";
    let script = format!(
        r#"case "$*" in *commit-tree*) cd {} && /usr/bin/git -c user.name=t -c user.email=t@t {other}; cd "$OLDPWD";; esac"#,
        repo.display(),
    );
    shop.around("after", &script);
    let why = refused(stage.rebase(&task, &old).await);
    assert_eq!(why, "The delivery branch has moved again. Try again.");
    shop.calm();
    let work = stage.look(&task).await;
    assert_eq!((versions(&work), now(&work)), (1, old.clone()));
    let work = stage.rebase(&task, &old).await.unwrap();
    assert_eq!((versions(&work), now(&work).base), (2, shop.tip()));
    stage.end().await;
}

/// The other process of the test below.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a part of other tests"]
async fn a_host_to_be_killed() {
    let Ok(given) = std::env::var("BOKI_TEST_HOST") else {
        return;
    };
    let given: Vec<String> = serde_json::from_str(&given).unwrap();
    let path = |at: usize| Path::new(&given[at]);
    let host = open(path(0), path(1), path(2), &given[3]).await;
    let candidate = given[5].clone();
    let done = host.work(&given[4], WorkAction::Rebase { candidate }).await;
    panic!("it lived on: {done:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_at_any_step_leaves_one_version_when_it_is_done_again() {
    let stage = Bench::new(0, false).await;
    let repo = stage.shop.repo.clone();
    let mut tasks = vec![];
    for n in 1..=4 {
        let task = stage
            .ready(&format!("Task-{n}"), &format!("echo {n} >{n}.txt"))
            .await;
        tasks.push(task);
    }
    let base = stage.move_on(first_line);
    let Bench { shop, host, .. } = stage;
    host.shutdown().await;
    drop(host);
    let kill = |what: &str| format!(r#"case "$*" in *{what}*) kill -9 $PPID;; esac"#);
    // The last one is the look after the record, which shows the change of the new version.
    let steps = [
        (kill("merge-tree"), 1),
        (kill("commit-tree"), 1),
        (kill("update-ref"), 1),
        (
            r#"case "$*" in *update-ref*) touch "$here/kept";; esac
            [ -f "$here/kept" ] && case "$*" in *--stat*|*--no-ext-diff*) kill -9 $PPID;; esac"#
                .to_owned(),
            2,
        ),
    ];
    for (task, (script, recorded)) in tasks.iter().zip(steps) {
        let file = shop.root.join("state/host/byok.sqlite");
        let old = {
            let host = shop.open().await;
            let old = now(&look(&host, task).await);
            host.shutdown().await;
            old
        };
        assert!(file.exists());
        shop.around("after", &script);
        let given = json!([
            shop.root,
            shop.code.socket(),
            shop.code.gh(),
            shop.url,
            task.id,
            old.id
        ]);
        let ended = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "a_host_to_be_killed"])
            .env("BOKI_TEST_HOST", given.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(ended.code(), None, "Boki was killed: {script}");
        shop.calm();
        let _ = fs::remove_file(shop.root.join("kept"));

        let host = shop.open().await;
        let work = look(&host, task).await;
        assert_eq!(versions(&work), recorded, "{script}");
        let candidate = old.id.clone();
        let again = WorkAction::Rebase { candidate };
        let work = host.work(&task.id, again).await.unwrap();
        assert_eq!((versions(&work), now(&work).base), (2, base.clone()));
        let kept = format!("refs/boki/candidates/{}", task.id);
        let refs = git(&repo, &["for-each-ref", &kept]);
        assert_eq!(refs.lines().count(), 2, "{script}: {refs}");
        host.shutdown().await;
    }
}
