//! What is known about a task's work, and what follows from it. No Host and no agent: the test tells
//! what the Host would have checked. The tasks are made with the isolated `hc` and GitHub.
#![cfg(target_os = "macos")]

mod common;

use std::path::Path;
use std::process::Command;
use std::slice;
use std::sync::Arc;

use boki_app::tasks::{
    Agent, Brief, By, Carried, CheckGap, CheckRule, Entry, Evidence, EvidenceStore, Fact, Facts,
    FailedCheck, Finding, Fix, HostStep, Kept, Lapse, Missing, Opinion, Origin, Outcome, Policy,
    Rebase, Record, Relation, Repository, Reviews, Seat, Seen, Sender, Stage, Step, Submission,
    Task, TaskAction, TaskChange, TaskCommand, TaskError, TaskQuery, TaskStore, UserStep, Verdict,
    Worth, decide,
};
use byok_kernel::TenantId;
use byok_store::runs::{Place, RowChange, RunStore as _, write_rows};
use byok_store::{SqliteStore, StoreError};
use common::code::CodeFixture;
use serde_json::json;
use tempfile::TempDir;

const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MOVED: &str = "dddddddddddddddddddddddddddddddddddddddd";
const FIRST: &str = "1111111111111111111111111111111111111111";
const SECOND: &str = "2222222222222222222222222222222222222222";
const THIRD: &str = "3333333333333333333333333333333333333333";
const FOURTH: &str = "4444444444444444444444444444444444444444";
const FIFTH: &str = "5555555555555555555555555555555555555555";
const AGAIN: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

fn tenant() -> TenantId {
    TenantId::new("tenant-boki").unwrap()
}

struct Desk {
    code: CodeFixture,
    tmp: TempDir,
    store: Arc<SqliteStore>,
    kept: Arc<EvidenceStore>,
    facts: Facts,
    requests: u32,
}

/// One trusted check and one independent review.
fn policy() -> Policy {
    Policy {
        checks: vec![rule("tests", "v1")],
        reviews: Some(needed(1)),
        ..Policy::default()
    }
}

fn rule(check: &str, definition: &str) -> CheckRule {
    CheckRule {
        check: check.into(),
        definition: definition.into(),
    }
}

fn needed(count: u8) -> Reviews {
    Reviews::Needed {
        count,
        other_model: false,
    }
}

fn other_models(count: u8) -> Reviews {
    Reviews::Needed {
        count,
        other_model: true,
    }
}

/// In a run of its own.
fn agent(id: &str, model: Option<&str>) -> Agent {
    Agent {
        id: id.into(),
        run: format!("run-of-{id}"),
        model: model.map(Into::into),
    }
}

fn dev() -> Agent {
    agent("dev", Some("large"))
}

fn reader() -> Agent {
    agent("reader", Some("bright"))
}

fn second_reader() -> Agent {
    agent("second", Some("clear"))
}

fn seat(id: &str, reviewer: Agent) -> Seat {
    Seat {
        id: id.into(),
        reviewer: reviewer.id,
        model: reviewer.model,
        input: "sha256:input".into(),
    }
}

fn passes() -> Opinion {
    Opinion::Passes { remarks: vec![] }
}

fn finding(problem: &str) -> Finding {
    Finding {
        problem: problem.into(),
        advice: "Convert before writing".into(),
        evidence: "export.rs:12".into(),
    }
}

fn blocks(problem: &str) -> Opinion {
    Opinion::Blocks {
        findings: vec![finding(problem)],
    }
}

fn evidence(candidate: &str, by: By, at: u64, fact: Fact) -> Evidence {
    Evidence {
        candidate: candidate.into(),
        fact,
        by,
        covers: "All of it".into(),
        limits: String::new(),
        at,
        artifact: "run/1".into(),
    }
}

fn check(candidate: &str, at: u64, outcome: Outcome) -> Evidence {
    let fact = Fact::Check {
        check: "tests".into(),
        definition: "v1".into(),
        outcome,
    };
    evidence(candidate, By::Boki, at, fact)
}

fn answer(candidate: &str, by: Agent, review: &str, opinion: Opinion) -> Evidence {
    let review = review.into();
    let fact = Fact::Review {
        review,
        full_input: opinion != Opinion::Ended,
        opinion,
    };
    evidence(candidate, By::Agent(by), 100, fact)
}

impl Desk {
    async fn new(delivery: Option<&str>) -> Self {
        let tmp = TempDir::new().unwrap();
        let folder = tmp.path().join("shop");
        std::fs::create_dir(&folder).unwrap();
        git_init(&folder, tmp.path());
        let code = CodeFixture::new();
        code.connect(&folder, "sample/shop");
        let store = Arc::new(SqliteStore::open(&tmp.path().join("boki.sqlite")).unwrap());
        let tasks = tasks(&store, &code);
        let send = |request: &str, action| {
            let request = request.into();
            tasks.command(TaskCommand { request, action }, 1)
        };
        let register = TaskAction::Register {
            folder: folder.to_str().unwrap().into(),
            target: None,
        };
        let project = send("register", register).await.unwrap().id;
        let create = TaskAction::Create {
            project,
            brief: Brief {
                title: "Export".into(),
                delivery: delivery.map(Into::into),
                ..Brief::default()
            },
            source: None,
            parent: None,
        };
        send("create", create).await.unwrap();
        let mut desk = Self {
            kept: Arc::new(EvidenceStore::new(store.clone(), tenant())),
            facts: Facts {
                task: load(&store, &code).await,
                policy: Some(policy()),
                repository: Repository {
                    host: "github.com".into(),
                    id: 7,
                },
                tip: delivery.map(|_| BASE.into()),
                delivered: Default::default(),
                now: 100,
                attests_reviewer_model: true,
            },
            code,
            tmp,
            store,
            requests: 0,
        };
        desk.facts.now = 100;
        desk
    }

    async fn change(&mut self, change: TaskChange) {
        let action = TaskAction::Change {
            task: self.facts.task.id.clone(),
            revision: self.facts.task.revision,
            change,
        };
        let request = self.request();
        let command = TaskCommand { request, action };
        let tasks = tasks(&self.store, &self.code);
        tasks.command(command, 1).await.unwrap();
        self.facts.task = load(&self.store, &self.code).await;
    }

    async fn edit(&mut self, change: impl FnOnce(&mut Brief)) {
        let mut brief = self.facts.task.brief.clone();
        change(&mut brief);
        self.change(TaskChange::Edit(brief)).await;
    }

    /// Adds so many pictures at once, as a Boki that has run for long would have.
    async fn fill(&self, candidate: &str, count: u64) {
        let task = &self.facts.task.id;
        let from = self.seen().await.record;
        for n in from + 1..=from + count {
            let mut rows = vec![];
            for (area, key, expected, body) in [
                (
                    "boki.task_evidence_head",
                    task.clone(),
                    Some(n - 1),
                    json!({ "format": 1 }),
                ),
                (
                    "boki.task_evidence",
                    format!("{task}/{n}"),
                    None,
                    json!({
                        "format": 1, "request": format!("fill-{n}"), "input": "", "at": 1,
                        "entry": {
                            "kind": "evidence", "candidate": candidate,
                            "fact": { "kind": "screenshot" }, "by": { "kind": "boki" },
                            "covers": "One page", "limits": "", "at": 1, "artifact": "run/1",
                        },
                    }),
                ),
            ] {
                let entry = area == "boki.task_evidence";
                rows.push(RowChange {
                    area: area.into(),
                    key,
                    expected,
                    body: body.to_string(),
                    places: entry.then(|| place(task, n)).into_iter().collect(),
                    ..RowChange::default()
                });
            }
            write_rows(&*self.store, &tenant(), vec![], rows)
                .await
                .unwrap();
        }
    }

    /// Where each round was told to start.
    async fn scopes(&self) -> Vec<Option<String>> {
        let record = self.kept.record(&self.facts.task.id).await.unwrap();
        record.rounds().map(|round| round.since.clone()).collect()
    }

    fn request(&mut self) -> String {
        self.requests += 1;
        format!("request-{}", self.requests)
    }

    async fn host(&mut self, step: HostStep) -> Result<Kept, TaskError> {
        let request = self.request();
        self.kept.host(&request, step, &self.facts).await
    }

    async fn report(&mut self, evidence: Evidence) -> String {
        self.host(HostStep::Report(evidence)).await.unwrap().id
    }

    async fn submit(&mut self, commit: &str, by: Agent) -> Result<Kept, TaskError> {
        let submission = self.submission(BASE, commit, by).await;
        self.host(HostStep::Submit(submission)).await
    }

    async fn submission(&self, base: &str, commit: &str, by: Agent) -> Submission {
        let record = self.kept.record(&self.facts.task.id).await.unwrap();
        Submission {
            attempt: record.attempt(),
            replaces: record.candidates().next_back().map(|last| last.id.clone()),
            told: record.revision(),
            base: base.into(),
            commit: commit.into(),
            implementers: vec![By::Agent(by)],
            limits: String::new(),
        }
    }

    /// Boki puts the present version on the commit where its target is now.
    async fn rebase(
        &mut self,
        of: &str,
        base: &str,
        commit: &str,
        same_patch: bool,
    ) -> Result<Kept, TaskError> {
        self.facts.tip = Some(base.into());
        let rebase = Rebase {
            of: of.into(),
            base: base.into(),
            commit: commit.into(),
            same_patch: same_patch.then(|| "sha256:patch".into()),
        };
        self.host(HostStep::Rebase(rebase)).await
    }

    fn carry(&mut self, on: bool) {
        self.facts.policy.as_mut().unwrap().carry_reviews = on;
    }

    /// A version whose check has passed.
    async fn verified(&mut self, commit: &str) -> String {
        let candidate = self.submit(commit, dev()).await.unwrap().id;
        self.report(check(&candidate, 100, Outcome::Passed)).await;
        candidate
    }

    async fn ask(&mut self, candidate: &str, seats: Vec<Seat>) -> Result<Kept, TaskError> {
        let since = self.verdict().await.since;
        let candidate = candidate.into();
        self.host(HostStep::Ask {
            candidate,
            since,
            seats,
        })
        .await
    }

    /// Asks one reviewer, who answers.
    async fn review(&mut self, candidate: &str, review: &str, opinion: Opinion) -> String {
        let seats = vec![seat(review, reader())];
        self.ask(candidate, seats).await.unwrap();
        self.report(answer(candidate, reader(), review, opinion))
            .await
    }

    async fn seen(&self) -> Seen {
        let record = self.kept.record(&self.facts.task.id).await.unwrap();
        Seen {
            task: self.facts.task.revision,
            record: record.revision(),
        }
    }

    async fn accept(&mut self, candidate: &str) -> Result<Kept, TaskError> {
        let seen = self.seen().await;
        let request = self.request();
        let candidate = candidate.into();
        let step = UserStep::Accept { candidate };
        self.kept.user(&request, step, seen, &self.facts).await
    }

    async fn send_back(&mut self, candidate: &str) -> Result<Kept, TaskError> {
        let seen = self.seen().await;
        let request = self.request();
        let step = UserStep::SendBack {
            candidate: candidate.into(),
            reason: "See the review".into(),
        };
        self.kept.user(&request, step, seen, &self.facts).await
    }

    async fn verdict(&self) -> Verdict {
        let record = self.kept.record(&self.facts.task.id).await.unwrap();
        decide(&record, &self.facts)
    }

    async fn stage(&self) -> Stage {
        self.verdict().await.stage
    }
}

fn tasks(store: &Arc<SqliteStore>, code: &CodeFixture) -> TaskStore {
    TaskStore::new_with_socket(
        store.clone(),
        tenant(),
        Some(code.socket().into()),
        code.gh(),
    )
}

/// The only task there is.
async fn load(store: &Arc<SqliteStore>, code: &CodeFixture) -> boki_app::tasks::Task {
    let tasks = tasks(store, code);
    let query = TaskQuery {
        limit: 1,
        ..TaskQuery::default()
    };
    tasks.view(query).await.unwrap().tasks.remove(0)
}

fn place(task: &str, at: u64) -> Place {
    Place {
        index: "task".into(),
        group: task.into(),
        at,
    }
}

fn git_init(folder: &Path, home: &Path) {
    let done = Command::new("git")
        .args(["init", "-q"])
        .current_dir(folder)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .status()
        .unwrap();
    assert!(done.success());
}

fn worth(verdict: &Verdict, evidence: &str) -> Worth {
    let mut judged = verdict.evidence.iter();
    judged.find(|one| one.evidence == evidence).unwrap().worth
}

fn relation(verdict: &Verdict, evidence: &str) -> Option<Relation> {
    let mut judged = verdict.evidence.iter();
    judged
        .find(|one| one.evidence == evidence)
        .unwrap()
        .relation
}

fn refused(result: Result<Kept, TaskError>) -> bool {
    matches!(result, Err(TaskError::Refused(_)))
}

fn stale(result: Result<Kept, TaskError>) -> bool {
    matches!(result, Err(TaskError::Stale))
}

#[tokio::test]
async fn work_that_passes_in_round_1_is_accepted_and_then_waits_for_its_delivery() {
    let mut desk = Desk::new(Some("main")).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::Working);
    assert_eq!(verdict.missing, [Missing::NoCandidate]);

    let one = desk.submit(FIRST, dev()).await.unwrap().id;
    // Once more changes nothing, but another maker of it is not passed over.
    assert!(!desk.submit(FIRST, dev()).await.unwrap().new);
    assert!(refused(desk.submit(FIRST, reader()).await));
    // An agent that says so, and a picture, prove nothing.
    let said = Evidence {
        by: By::Agent(dev()),
        ..check(&one, 100, Outcome::Passed)
    };
    let said = desk.report(said).await;
    let picture = evidence(&one, By::Boki, 100, Fact::Screenshot);
    let picture = desk.report(picture).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::Verifying);
    assert_eq!(worth(&verdict, &picture), Worth::ToLookAt);
    let gap = Missing::Check {
        check: "tests".into(),
        why: CheckGap::NotCounted {
            evidence: said,
            worth: Worth::OnlySaid,
        },
    };
    assert!(verdict.missing.contains(&gap), "{verdict:?}");
    // Nobody reviews what was not checked.
    assert!(refused(desk.ask(&one, vec![seat("r1", reader())]).await));

    desk.report(check(&one, 100, Outcome::Passed)).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::InReview);
    assert!(verdict.allows(Step::AskReview));
    assert!(refused(desk.accept(&one).await));
    desk.review(&one, "r1", passes()).await;
    let verdict = desk.verdict().await;
    assert_eq!((verdict.stage, verdict.round), (Stage::ToAccept, Some(1)));
    assert_eq!(verdict.missing, []);
    assert!(!verdict.allows(Step::Deliver));

    desk.accept(&one).await.unwrap();
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::ToDeliver);
    assert!(verdict.allows(Step::Deliver));
    let twice = desk.accept(&one).await;
    assert!(refused(twice));

    // All of it is on disk.
    let store = SqliteStore::open(&desk.tmp.path().join("boki.sqlite")).unwrap();
    desk.kept = Arc::new(EvidenceStore::new(Arc::new(store), tenant()));
    assert_eq!(desk.verdict().await, verdict);

    // The target is at the work itself, so it has not moved away from it.
    desk.facts.tip = Some(FIRST.into());
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::ToDeliver);
    assert!(!verdict.allows(Step::Deliver));
}

#[tokio::test]
async fn a_finding_is_fixed_in_round_2_which_reads_the_fix() {
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().incremental_review = true;
    let one = desk.verified(FIRST).await;
    let found = desk.review(&one, "r1", blocks("Wrong zone")).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::InReview);
    assert_eq!(verdict.steps, [Step::SendBack]);
    // Only the user sends it back.
    assert!(refused(desk.submit(SECOND, dev()).await));
    desk.send_back(&one).await.unwrap();
    let verdict = desk.verdict().await;
    assert_eq!((verdict.stage, verdict.attempt), (Stage::Working, 2));
    assert!(refused(desk.submit(FIRST, dev()).await));

    // Someone else goes on. Who made the first version is still no reviewer of the second.
    let other = agent("other", Some("fourth"));
    let two = desk.submit(SECOND, other).await.unwrap().id;
    desk.report(check(&two, 100, Outcome::Passed)).await;
    assert!(refused(desk.ask(&two, vec![seat("r2", dev())]).await));
    desk.review(&two, "r2", passes()).await;
    let verdict = desk.verdict().await;
    assert_eq!((verdict.stage, verdict.round), (Stage::ToAccept, Some(2)));
    assert_eq!(worth(&verdict, &found), Worth::OtherCandidate);
    let record = desk.kept.record(&desk.facts.task.id).await.unwrap();
    let round = record.rounds().next_back().unwrap();
    assert_eq!(round.since.as_deref(), Some(one.as_str()));

    // What passed ends the count, so a target that moves again and again never uses it up.
    desk.accept(&two).await.unwrap();
    desk.facts.tip = Some(MOVED.into());
    let submission = desk.submission(MOVED, THIRD, dev()).await;
    let three = desk.host(HostStep::Submit(submission)).await.unwrap().id;
    desk.report(check(&three, 100, Outcome::Passed)).await;
    desk.review(&three, "r3", passes()).await;
    let verdict = desk.verdict().await;
    assert_eq!((verdict.stage, verdict.round), (Stage::ToAccept, Some(1)));
}

#[tokio::test]
async fn what_round_2_still_finds_stops_the_work() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", blocks("Wrong zone")).await;
    desk.send_back(&one).await.unwrap();
    let two = desk.verified(SECOND).await;
    let found = desk.review(&two, "r2", blocks("Wrong day")).await;

    let verdict = desk.verdict().await;
    assert_eq!((verdict.stage, verdict.round), (Stage::Blocked, Some(2)));
    let blocking = Missing::Blocking(Fix {
        evidence: found.clone(),
        finding: finding("Wrong day"),
    });
    assert!(verdict.missing.contains(&blocking), "{verdict:?}");
    assert_eq!(verdict.steps, []);
    assert!(refused(desk.accept(&two).await));
    assert!(refused(desk.send_back(&two).await));
    assert!(refused(desk.submit(THIRD, dev()).await));
    assert!(refused(desk.ask(&two, vec![seat("r3", reader())]).await));
    // Time and another policy do not take a finding away.
    desk.facts.now = 1_000_000;
    let policy = desk.facts.policy.as_mut().unwrap();
    policy.valid_ms = Some(10);
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::Blocked);
    assert_eq!(worth(&verdict, &found), Worth::Counts);
}

#[tokio::test]
async fn a_round_that_was_cut_short_is_neither_used_up_nor_forgotten() {
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().incremental_review = true;
    let one = desk.verified(FIRST).await;
    desk.ask(&one, vec![seat("r1", reader())]).await.unwrap();
    // The work changes while the reviewer still reads, so the next one reads all of it.
    let two = desk.verified(SECOND).await;
    desk.review(&two, "r2", blocks("Wrong zone")).await;
    assert_eq!(desk.verdict().await.round, Some(1));
    desk.send_back(&two).await.unwrap();
    let three = desk.verified(THIRD).await;
    desk.ask(&three, vec![seat("r3", reader())]).await.unwrap();
    let four = desk.verified(FOURTH).await;
    desk.ask(&four, vec![seat("r4", reader())]).await.unwrap();
    assert_eq!(desk.verdict().await.round, Some(2));
    let since = Some(two);
    let expected = [None, None, since.clone(), since];
    assert_eq!(desk.scopes().await, expected);
}

/// The second version of a task whose first one was blocked and sent back. Its review is open.
async fn in_round_2() -> (Desk, String) {
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().incremental_review = true;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", blocks("Wrong zone")).await;
    desk.send_back(&one).await.unwrap();
    let two = desk.verified(SECOND).await;
    desk.ask(&two, vec![seat("r2", reader())]).await.unwrap();
    (desk, two)
}

#[tokio::test]
async fn a_late_finding_of_round_2_stops_the_work_whenever_it_comes() {
    // How far the work has gone on without the answer.
    for steps in 0..=5 {
        for send_back in [false, true] {
            let (mut desk, two) = in_round_2().await;
            if send_back {
                desk.send_back(&two).await.unwrap();
            }
            let mut three = two.clone();
            if steps > 0 {
                three = desk.submit(THIRD, dev()).await.unwrap().id;
            }
            if steps > 1 {
                desk.report(check(&three, 100, Outcome::Passed)).await;
            }
            if steps > 2 {
                desk.ask(&three, vec![seat("r3", second_reader())])
                    .await
                    .unwrap();
            }
            if steps > 3 {
                let passed = answer(&three, second_reader(), "r3", passes());
                desk.report(passed).await;
                assert_eq!(desk.stage().await, Stage::ToAccept);
            }
            if steps > 4 {
                desk.accept(&three).await.unwrap();
            }
            let late = answer(&two, reader(), "r2", blocks("Loses money"));
            let late = desk.report(late).await;
            let verdict = desk.verdict().await;
            let case = format!("{steps} {send_back} {verdict:?}");
            assert_eq!(verdict.stage, Stage::Blocked, "{case}");
            assert_eq!(verdict.steps, [], "{case}");
            assert_eq!(worth(&verdict, &late), Worth::Counts, "{case}");
            let blocking = Missing::Blocking(Fix {
                evidence: late,
                finding: finding("Loses money"),
            });
            assert!(verdict.missing.contains(&blocking), "{case}");
            assert!(steps < 3 || verdict.round == Some(2), "{case}");
            assert!(refused(desk.submit(FOURTH, dev()).await), "{case}");
        }
    }
}

#[tokio::test]
async fn a_late_finding_that_nobody_sent_back_waits_for_the_user() {
    for (sent_back, asked) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("{sent_back} {asked}");
        let mut desk = Desk::new(Some("main")).await;
        let one = desk.verified(FIRST).await;
        desk.ask(&one, vec![seat("r1", reader())]).await.unwrap();
        if sent_back {
            desk.send_back(&one).await.unwrap();
        }
        let two = desk.verified(SECOND).await;
        if asked {
            desk.review(&two, "r2", passes()).await;
            assert_eq!(desk.stage().await, Stage::ToAccept, "{case}");
            desk.accept(&two).await.unwrap();
        }
        let late = answer(&one, reader(), "r1", blocks("Loses money"));
        desk.report(late).await;
        let verdict = desk.verdict().await;
        assert_eq!(verdict.steps, [Step::SendBack], "{case}");
        assert_eq!(verdict.stage, Stage::InReview, "{case}");
        let blocking = |missing: &Missing| matches!(missing, Missing::Blocking(fix) if fix.finding == finding("Loses money"));
        assert!(verdict.missing.iter().any(blocking), "{case}");
        assert!(refused(desk.accept(&two).await), "{case}");

        // One fix was asked for by now, so this is round 2, and the last one.
        desk.send_back(&two).await.unwrap();
        let three = desk.verified(THIRD).await;
        assert!(desk.verdict().await.allows(Step::AskReview), "{case}");
        desk.review(&three, "r3", blocks("Wrong day")).await;
        let verdict = desk.verdict().await;
        assert_eq!(verdict.round, Some(2), "{case}");
        assert_eq!(verdict.stage, Stage::Blocked, "{case}");
    }
}

#[tokio::test]
async fn a_late_answer_does_not_change_a_round_that_is_over() {
    // The first version goes back while it is read. The second is blocked in round 1 and fixed.
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    desk.ask(&one, vec![seat("r1", reader())]).await.unwrap();
    desk.send_back(&one).await.unwrap();
    let two = desk.verified(SECOND).await;
    let fixed = desk.review(&two, "r2", blocks("Wrong day")).await;
    assert_eq!(desk.verdict().await.round, Some(1));
    desk.send_back(&two).await.unwrap();
    let three = desk.verified(THIRD).await;
    desk.review(&three, "r3", passes()).await;
    desk.accept(&three).await.unwrap();
    let late = answer(&one, reader(), "r1", blocks("Wrong zone"));
    let late = desk.report(late).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::InReview);
    assert_eq!(verdict.steps, [Step::SendBack]);
    assert_eq!(worth(&verdict, &late), Worth::Counts);
    assert_eq!(worth(&verdict, &fixed), Worth::OtherCandidate);

    // What round 2 has stopped is not opened again by a pass of the version before.
    let (mut desk, two) = in_round_2().await;
    let three = desk.verified(THIRD).await;
    let stop = desk.review(&three, "r3", blocks("Wrong day")).await;
    assert_eq!(desk.stage().await, Stage::Blocked);
    desk.report(answer(&two, reader(), "r2", passes())).await;
    let verdict = desk.verdict().await;
    assert_eq!((verdict.stage, verdict.round), (Stage::Blocked, Some(2)));
    assert_eq!(verdict.steps, []);
    assert_eq!(worth(&verdict, &stop), Worth::Counts);
}

#[tokio::test]
async fn a_finding_that_comes_while_the_work_goes_on_is_handed_over_with_the_next_version() {
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().incremental_review = true;
    let one = desk.verified(FIRST).await;
    desk.ask(&one, vec![seat("r1", reader())]).await.unwrap();
    desk.send_back(&one).await.unwrap();
    // Made without knowing what comes in now.
    let unaware = desk.submission(BASE, SECOND, dev()).await;
    let late = answer(&one, reader(), "r1", blocks("Wrong zone"));
    let fix = Fix {
        evidence: desk.report(late).await,
        finding: finding("Wrong zone"),
    };
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::Working);
    assert!(verdict.missing.contains(&Missing::Blocking(fix.clone())));
    assert!(stale(desk.host(HostStep::Submit(unaware)).await));

    let two = desk.verified(SECOND).await;
    let verdict = desk.verdict().await;
    assert!(verdict.allows(Step::AskReview), "{verdict:?}");
    assert_eq!(verdict.fixes, slice::from_ref(&fix));
    desk.review(&two, "r2", passes()).await;
    let verdict = desk.verdict().await;
    assert_eq!((verdict.stage, verdict.round), (Stage::ToAccept, Some(2)));
    assert_eq!(desk.scopes().await, [None, Some(one)]);

    // The next one is not made for it any more.
    desk.verified(THIRD).await;
    assert_eq!(desk.verdict().await.fixes, []);

    // One finding before it was sent back, and one after.
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    let both = vec![seat("r1", reader()), seat("r2", second_reader())];
    desk.ask(&one, both).await.unwrap();
    desk.report(answer(&one, reader(), "r1", blocks("Wrong zone")))
        .await;
    desk.send_back(&one).await.unwrap();
    desk.report(answer(&one, second_reader(), "r2", blocks("Wrong day")))
        .await;
    desk.verified(SECOND).await;
    assert_eq!(desk.verdict().await.fixes.len(), 2);

    // What the user sends back is there to look at in the same way.
    let (desk, _) = in_round_2().await;
    let fixes = desk.verdict().await.fixes;
    assert_eq!(fixes.len(), 1);
    assert_eq!(fixes[0].finding, finding("Wrong zone"));
}

#[tokio::test]
async fn what_passed_is_read_anew_when_something_else_is_asked_for() {
    for stricter in [false, true] {
        let (mut desk, two) = in_round_2().await;
        desk.report(answer(&two, reader(), "r2", passes())).await;
        desk.accept(&two).await.unwrap();
        if stricter {
            desk.facts.policy.as_mut().unwrap().reviews = Some(other_models(1));
        } else {
            desk.edit(|brief| brief.goal = "Export all of it".into())
                .await;
        }
        desk.review(&two, "r3", blocks("Not all of it")).await;
        assert_eq!(desk.scopes().await.last(), Some(&None));
        let verdict = desk.verdict().await;
        assert_eq!((verdict.stage, verdict.round), (Stage::InReview, Some(1)));
        assert_eq!(verdict.steps, [Step::SendBack]);
        assert_eq!(verdict.fixes, []);
        desk.send_back(&two).await.unwrap();
        let three = desk.verified(THIRD).await;
        desk.review(&three, "r4", blocks("Still not")).await;
        let verdict = desk.verdict().await;
        assert_eq!((verdict.stage, verdict.round), (Stage::Blocked, Some(2)));
    }

    // What nobody has passed goes on in its round, whatever is asked for now.
    let (mut desk, two) = in_round_2().await;
    desk.report(answer(&two, reader(), "r2", Opinion::Ended))
        .await;
    desk.edit(|brief| brief.goal = "Export all of it".into())
        .await;
    desk.review(&two, "r3", blocks("Not all of it")).await;
    assert_eq!(desk.stage().await, Stage::Blocked);

    // Asked again for the same, it is still round 2.
    let (mut desk, two) = in_round_2().await;
    desk.report(answer(&two, reader(), "r2", passes())).await;
    desk.facts.policy.as_mut().unwrap().valid_ms = Some(10);
    desk.facts.now = 111;
    desk.report(check(&two, 111, Outcome::Passed)).await;
    desk.review(&two, "r3", blocks("Wrong day")).await;
    assert_eq!(desk.stage().await, Stage::Blocked);
}

#[tokio::test]
async fn nobody_sends_back_a_finding_that_they_have_not_seen() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    desk.ask(&one, vec![seat("r1", reader())]).await.unwrap();
    let two = desk.verified(SECOND).await;
    let seen = desk.seen().await;
    desk.report(answer(&one, reader(), "r1", blocks("Loses money")))
        .await;
    let step = UserStep::SendBack {
        candidate: two.clone(),
        reason: "The title is wrong".into(),
    };
    assert!(stale(
        desk.kept.user("press", step, seen, &desk.facts).await
    ));
    desk.send_back(&two).await.unwrap();
}

#[tokio::test]
async fn only_what_was_read_as_strictly_is_not_read_again() {
    // A stricter policy between the rounds.
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().incremental_review = true;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", blocks("Wrong zone")).await;
    desk.send_back(&one).await.unwrap();
    desk.facts.policy.as_mut().unwrap().reviews = Some(other_models(2));
    let two = desk.verified(SECOND).await;
    let both = || vec![seat("r2", reader()), seat("r3", second_reader())];
    desk.ask(&two, both()).await.unwrap();
    assert_eq!(desk.scopes().await, [None, None]);

    // And on the version that round 2 has passed already.
    let (mut desk, two) = in_round_2().await;
    desk.report(answer(&two, reader(), "r2", passes())).await;
    assert_eq!(desk.stage().await, Stage::ToAccept);
    desk.facts.policy.as_mut().unwrap().reviews = Some(other_models(2));
    let both = vec![seat("r3", reader()), seat("r4", second_reader())];
    desk.ask(&two, both).await.unwrap();
    let scopes = desk.scopes().await;
    assert!(scopes[1].is_some());
    assert_eq!(scopes[2], None);

    // What one of two reviewers has not finished was not read.
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    let both = vec![seat("r1", reader()), seat("r2", second_reader())];
    desk.ask(&one, both).await.unwrap();
    desk.report(answer(&one, reader(), "r1", blocks("Wrong zone")))
        .await;
    desk.send_back(&one).await.unwrap();
    let two = desk.verified(SECOND).await;
    desk.ask(&two, vec![seat("r3", reader())]).await.unwrap();
    assert_eq!(desk.scopes().await, [None, None]);

    // Another goal is another way to read it too.
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", blocks("Wrong zone")).await;
    desk.send_back(&one).await.unwrap();
    desk.edit(|brief| brief.goal = "Export all of it".into())
        .await;
    let two = desk.verified(SECOND).await;
    desk.ask(&two, vec![seat("r2", reader())]).await.unwrap();
    assert_eq!(desk.scopes().await, [None, None]);
}

#[tokio::test]
async fn a_separate_reviewer_counts_and_how_it_relates_is_shown() {
    for (model, expected) in [
        (None, Relation::Unknown),
        (Some("large"), Relation::SameModel),
        (Some("bright"), Relation::OtherModel),
    ] {
        let mut desk = Desk::new(Some("main")).await;
        let one = desk.verified(FIRST).await;
        let reviewer = agent("reader", model);
        desk.ask(&one, vec![seat("r1", reviewer.clone())])
            .await
            .unwrap();
        let passed = desk.report(answer(&one, reviewer, "r1", passes())).await;
        let verdict = desk.verdict().await;
        assert_eq!(verdict.stage, Stage::ToAccept);
        assert_eq!(worth(&verdict, &passed), Worth::Counts);
        assert_eq!(relation(&verdict, &passed), Some(expected));
    }

    // Who made the change is no reviewer of it, whatever it calls itself or its model.
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    let renamed_model = agent("dev", Some("bright"));
    assert!(refused(
        desk.ask(&one, vec![seat("r1", renamed_model)]).await
    ));
    let renamed = Agent {
        run: dev().run,
        ..reader()
    };
    desk.ask(&one, vec![seat("r1", renamed.clone())])
        .await
        .unwrap();
    let own = desk.report(answer(&one, renamed, "r1", passes())).await;
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &own), Worth::NotIndependent);
    assert_eq!(relation(&verdict, &own), Some(Relation::Implementer));
    assert_eq!(verdict.stage, Stage::InReview);
    assert!(refused(desk.accept(&one).await));

    // One that is gone is replaced in the same round.
    desk.ask(&one, vec![seat("r3", reader())]).await.unwrap();
    let fourth = || vec![seat("r4", second_reader())];
    assert!(refused(desk.ask(&one, fourth()).await));
    let gone = Evidence {
        by: By::Boki,
        ..answer(&one, reader(), "r3", Opinion::Ended)
    };
    let gone = desk.report(gone).await;
    assert_eq!(worth(&desk.verdict().await, &gone), Worth::NoAnswer);
    desk.ask(&one, fourth()).await.unwrap();
    // Nobody answers for someone else.
    let for_other = HostStep::Report(answer(&one, reader(), "r4", passes()));
    assert!(refused(desk.host(for_other).await));
    desk.report(answer(&one, second_reader(), "r4", passes()))
        .await;
    let verdict = desk.verdict().await;
    assert_eq!((verdict.stage, verdict.round), (Stage::ToAccept, Some(1)));
}

#[tokio::test]
async fn where_another_model_is_wanted_only_one_known_to_differ_counts() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    // Enough for the policy so far, and not for a stricter one.
    let loose = agent("loose", None);
    desk.ask(&one, vec![seat("r1", loose.clone())])
        .await
        .unwrap();
    let before = desk.report(answer(&one, loose, "r1", passes())).await;
    assert_eq!(desk.stage().await, Stage::ToAccept);
    desk.facts.policy.as_mut().unwrap().reviews = Some(other_models(2));
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::InReview);
    assert_eq!(worth(&verdict, &before), Worth::OtherPolicy);

    let known = seat("r2", agent("same", Some("large")));
    assert!(refused(desk.ask(&one, vec![known]).await));
    // It was asked as another model. The report shows which one ran.
    let posing = |model| agent("posing", model);
    let unknown = agent("unknown", None);
    let both = vec![
        seat("r2", posing(Some("bright"))),
        seat("r3", unknown.clone()),
    ];
    desk.ask(&one, both).await.unwrap();
    let same = answer(&one, posing(Some("large")), "r2", passes());
    let same = desk.report(same).await;
    let unknown = desk.report(answer(&one, unknown, "r3", passes())).await;
    let verdict = desk.verdict().await;
    for (review, expected) in [(&same, Relation::SameModel), (&unknown, Relation::Unknown)] {
        assert_eq!(worth(&verdict, review), Worth::NotOtherModel);
        assert_eq!(relation(&verdict, review), Some(expected));
    }
    let missing = |have| Missing::Reviews {
        needed: 2,
        have,
        other_model: true,
    };
    assert_eq!(verdict.missing, [missing(0)]);
    assert!(refused(desk.accept(&one).await));

    // Two of the same model are one.
    desk.review(&one, "r4", passes()).await;
    let twin = agent("twin", Some("bright"));
    desk.ask(&one, vec![seat("r5", twin.clone())])
        .await
        .unwrap();
    let twin = desk.report(answer(&one, twin, "r5", passes())).await;
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &twin), Worth::SameReviewer);
    assert_eq!(verdict.missing, [missing(1)]);
    desk.ask(&one, vec![seat("r6", second_reader())])
        .await
        .unwrap();
    desk.report(answer(&one, second_reader(), "r6", passes()))
        .await;
    assert_eq!(desk.stage().await, Stage::ToAccept);
}

#[tokio::test]
async fn of_two_reviews_neither_hides_the_other() {
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().reviews = Some(needed(2));
    let one = desk.verified(FIRST).await;
    let twice = vec![seat("r1", reader()), seat("r2", reader())];
    assert!(refused(desk.ask(&one, twice).await));
    let both = vec![seat("r1", reader()), seat("r2", second_reader())];
    desk.ask(&one, both).await.unwrap();
    desk.report(answer(&one, reader(), "r1", passes())).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::InReview);
    let open = Missing::OpenReview(seat("r2", second_reader()));
    assert!(verdict.missing.contains(&open), "{verdict:?}");
    // Even when one would be enough by now.
    desk.facts.policy.as_mut().unwrap().reviews = Some(needed(1));
    assert!(desk.verdict().await.missing.contains(&open));
    desk.facts.policy.as_mut().unwrap().reviews = Some(needed(2));
    assert!(refused(desk.accept(&one).await));

    let late = answer(&one, second_reader(), "r2", blocks("Wrong zone"));
    desk.report(late).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.steps, [Step::SendBack]);
    let again = HostStep::Report(answer(&one, second_reader(), "r2", passes()));
    assert!(refused(desk.host(again).await));
    assert_eq!(desk.verdict().await, verdict);

    // One reviewer who is asked twice is still one.
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().reviews = Some(needed(2));
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", passes()).await;
    desk.ask(&one, vec![seat("r2", reader())]).await.unwrap();
    let in_another_run = Agent {
        run: "another-run".into(),
        ..reader()
    };
    let twice = desk
        .report(answer(&one, in_another_run, "r2", passes()))
        .await;
    // Nor does another name for the same run make it a second one.
    let renamed = Agent {
        run: reader().run,
        ..second_reader()
    };
    desk.ask(&one, vec![seat("r3", renamed.clone())])
        .await
        .unwrap();
    let renamed = desk.report(answer(&one, renamed, "r3", passes())).await;
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &twice), Worth::SameReviewer);
    assert_eq!(worth(&verdict, &renamed), Worth::SameReviewer);
    let missing = Missing::Reviews {
        needed: 2,
        have: 1,
        other_model: false,
    };
    assert_eq!(verdict.missing, [missing]);
    // Here two reviewers may well use the same model.
    let twin = agent("twin", reader().model.as_deref());
    desk.ask(&one, vec![seat("r4", twin.clone())])
        .await
        .unwrap();
    desk.report(answer(&one, twin, "r4", passes())).await;
    assert_eq!(desk.stage().await, Stage::ToAccept);
}

#[tokio::test]
async fn a_pass_counts_only_for_what_it_was_given_for() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    let passed = desk.review(&one, "r1", passes()).await;
    assert_eq!(desk.stage().await, Stage::ToAccept);

    let was = desk.facts.clone();
    desk.facts.policy.as_mut().unwrap().valid_ms = Some(10);
    desk.facts.now = 111;
    let checked = desk.verdict().await.evidence[0].evidence.clone();
    assert_eq!(worth(&desk.verdict().await, &checked), Worth::Expired);
    assert_eq!(worth(&desk.verdict().await, &passed), Worth::Expired);
    desk.facts = was.clone();

    // Another number of reviews says nothing about the check.
    desk.facts.policy.as_mut().unwrap().reviews = Some(needed(2));
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &checked), Worth::Counts);
    assert_eq!(worth(&verdict, &passed), Worth::OtherPolicy);
    desk.facts.policy.as_mut().unwrap().checks = vec![rule("tests", "v2")];
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &checked), Worth::OtherDefinition);
    assert!(verdict.allows(Step::RunChecks));
    desk.facts = was;

    // A new version has nothing yet, and what still comes in for the old one does not help it.
    let two = desk.submit(SECOND, dev()).await.unwrap().id;
    let late = desk.report(check(&one, 100, Outcome::Passed)).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::Verifying);
    for old in [&checked, &passed, &late] {
        assert_eq!(worth(&verdict, old), Worth::OtherCandidate);
    }
    let not_run = Missing::Check {
        check: "tests".into(),
        why: CheckGap::NotRun,
    };
    assert!(verdict.missing.contains(&not_run), "{verdict:?}");
    assert!(stale(desk.accept(&one).await));
    assert!(refused(desk.accept(&two).await));
}

#[tokio::test]
async fn a_moved_target_needs_a_new_version_and_a_new_acceptance() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    let passed = desk.review(&one, "r1", passes()).await;
    desk.accept(&one).await.unwrap();

    desk.facts.tip = None;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::ToDeliver);
    assert_eq!(verdict.missing, [Missing::TargetUnknown]);
    assert!(!verdict.allows(Step::Deliver));

    desk.facts.tip = Some(MOVED.into());
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::Verifying);
    let moved = Missing::TargetMoved { to: MOVED.into() };
    assert!(verdict.missing.contains(&moved), "{verdict:?}");
    assert_eq!(worth(&verdict, &passed), Worth::OtherBase);
    let lapsed = verdict.accepted.as_ref().unwrap().lapsed;
    assert_eq!(lapsed, Some(Lapse::OtherBase));
    assert!(!verdict.allows(Step::Deliver) && !verdict.allows(Step::RunChecks));
    assert!(refused(desk.accept(&one).await));

    let submission = desk.submission(MOVED, SECOND, dev()).await;
    let two = desk.host(HostStep::Submit(submission)).await.unwrap().id;
    desk.report(check(&two, 100, Outcome::Passed)).await;
    desk.review(&two, "r2", passes()).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::ToAccept);
    assert_eq!(
        verdict.accepted.unwrap().lapsed,
        Some(Lapse::OtherCandidate)
    );

    // The user now wants it somewhere else.
    desk.edit(|brief| brief.delivery = Some("next".into()))
        .await;
    let verdict = desk.verdict().await;
    assert!(verdict.missing.contains(&Missing::OtherTarget));
    desk.facts.repository.id = 8;
    let verdict = desk.verdict().await;
    assert!(verdict.missing.contains(&Missing::OtherRepository));
}

#[tokio::test]
async fn a_version_that_passed_can_be_put_on_a_new_base_again_and_again() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    // Nothing has moved.
    assert!(!desk.verdict().await.allows(Step::Rebase));
    assert!(refused(desk.rebase(&one, BASE, SECOND, true).await));
    desk.review(&one, "r1", blocks("Wrong currency")).await;
    desk.send_back(&one).await.unwrap();
    let mut last = desk.verified(SECOND).await;
    desk.review(&last, "r2", passes()).await;
    desk.accept(&last).await.unwrap();

    for (base, commit, review) in [(MOVED, THIRD, "r3"), (AGAIN, FOURTH, "r4")] {
        let next = desk.rebase(&last, base, commit, true).await.unwrap().id;
        // Another window was a little later.
        let again = desk.rebase(&last, base, FIFTH, true).await.unwrap();
        assert_eq!((&again.id, again.new), (&next, false));
        assert!(stale(desk.rebase(&one, base, FIFTH, true).await));
        let verdict = desk.verdict().await;
        let version = verdict.candidate.as_ref().unwrap();
        assert_eq!((&*version.id, &*version.base), (&*next, base));
        assert_eq!(version.implementers, [By::Boki]);
        // The project has not said that a review may be carried over.
        let of = last.clone();
        assert_eq!(version.origin, Origin::Rebase { of, carried: None });
        assert_eq!(
            verdict.accepted.as_ref().unwrap().lapsed,
            Some(Lapse::OtherCandidate)
        );
        // Everything is asked for again, and it is the first round of all.
        assert_eq!(verdict.stage, Stage::Verifying);
        assert_eq!((verdict.attempt, &verdict.fixes[..]), (2, &[][..]));
        desk.report(check(&next, 100, Outcome::Passed)).await;
        desk.review(&next, review, passes()).await;
        let verdict = desk.verdict().await;
        assert_eq!((verdict.stage, verdict.round), (Stage::ToAccept, Some(1)));
        desk.accept(&next).await.unwrap();
        last = next;
    }
    assert_eq!(desk.scopes().await.last(), Some(&None));
}

#[tokio::test]
async fn a_version_that_was_sent_back_is_not_put_up_again() {
    for opinion in [blocks("Wrong currency"), passes()] {
        let blocked = matches!(opinion, Opinion::Blocks { .. });
        let mut desk = Desk::new(Some("main")).await;
        let one = desk.verified(FIRST).await;
        let said = desk.review(&one, "r1", opinion).await;
        desk.send_back(&one).await.unwrap();
        desk.facts.tip = Some(MOVED.into());
        let submission = desk.submission(MOVED, SECOND, dev()).await;
        let two = desk.host(HostStep::Submit(submission)).await.unwrap().id;
        let again = desk.rebase(&two, BASE, FIRST, true).await;
        let same = "Nothing has changed since this was sent back.";
        assert!(
            matches!(again, Err(TaskError::Refused(why)) if why == same),
            "{again:?}"
        );
        if !blocked {
            continue;
        }
        // Even if it were there again, a finding never counts as a pass.
        let mut record = desk.kept.record(&desk.facts.task.id).await.unwrap();
        record.entries.push(record.entries[0].clone());
        let verdict = decide(&record, &desk.facts);
        assert_eq!(verdict.candidate.as_ref().unwrap().id, one);
        assert_eq!(worth(&verdict, &said), Worth::HandedOver);
        assert!(!verdict.allows(Step::Accept) && verdict.allows(Step::AskReview));
    }
}

#[tokio::test]
async fn whoever_made_it_is_no_reviewer_on_a_new_base_either() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    let two = desk.rebase(&one, MOVED, SECOND, true).await.unwrap().id;
    desk.report(check(&two, 100, Outcome::Passed)).await;
    let renamed = Agent {
        run: dev().run,
        ..reader()
    };
    let own = vec![seat("r1", renamed.clone())];
    desk.ask(&two, own).await.unwrap();
    let own = desk.report(answer(&two, renamed, "r1", passes())).await;
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &own), Worth::NotIndependent);
    // One whose model nobody knows stays unknown.
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().reviews = Some(other_models(1));
    let one = desk.submit(FIRST, agent("dev", None)).await.unwrap().id;
    desk.rebase(&one, MOVED, SECOND, true).await.unwrap();
    let missing = desk.verdict().await.missing;
    assert!(missing.contains(&Missing::ImplementerModelUnknown));
}

#[tokio::test]
async fn a_new_base_puts_no_finding_right() {
    let mut desk = Desk::new(Some("main")).await;
    desk.carry(true);
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", blocks("Wrong currency")).await;
    let two = desk.rebase(&one, MOVED, SECOND, true).await.unwrap().id;
    let verdict = desk.verdict().await;
    let mut missing = verdict.missing.iter();
    assert!(missing.any(|it| matches!(it, Missing::Blocking(_))));
    assert!(verdict.fixes.is_empty() && !verdict.allows(Step::RunChecks));
    let origin = verdict.candidate.unwrap().origin;
    assert!(matches!(origin, Origin::Rebase { carried: None, .. }));

    // Only the next version puts it right, and is in round 2.
    desk.send_back(&two).await.unwrap();
    let submission = desk.submission(MOVED, THIRD, dev()).await;
    let three = desk.host(HostStep::Submit(submission)).await.unwrap().id;
    desk.report(check(&three, 100, Outcome::Passed)).await;
    assert_eq!(desk.verdict().await.fixes.len(), 1);
    desk.review(&three, "r2", blocks("Still wrong")).await;
    // What stops the work stops it on every base.
    assert_eq!(desk.stage().await, Stage::Blocked);
    assert!(refused(desk.rebase(&three, AGAIN, FOURTH, true).await));
}

#[tokio::test]
async fn a_review_of_what_changed_goes_on_counting_for_the_same_patch() {
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().incremental_review = true;
    desk.carry(true);
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", blocks("Wrong currency")).await;
    desk.send_back(&one).await.unwrap();
    let two = desk.verified(SECOND).await;
    let said = desk.review(&two, "r2", passes()).await;
    assert_eq!(desk.scopes().await.last(), Some(&Some(one)));
    let three = desk.rebase(&two, MOVED, THIRD, true).await.unwrap().id;
    desk.report(check(&three, 100, Outcome::Passed)).await;
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &said), Worth::Counts);
    assert_eq!(verdict.stage, Stage::ToAccept);
}

#[tokio::test]
async fn a_review_of_the_old_base_is_no_ground_once_the_project_wants_none() {
    for on in [true, false] {
        let mut desk = Desk::new(Some("main")).await;
        let policy = desk.facts.policy.as_mut().unwrap();
        policy.reviews = Some(needed(2));
        policy.incremental_review = true;
        desk.carry(true);
        // One has read it before the new base, and the other one after it.
        let one = desk.verified(FIRST).await;
        desk.review(&one, "r1", passes()).await;
        let two = desk.rebase(&one, MOVED, SECOND, true).await.unwrap().id;
        desk.report(check(&two, 100, Outcome::Passed)).await;
        desk.ask(&two, vec![seat("r2", second_reader())])
            .await
            .unwrap();
        let found = answer(&two, second_reader(), "r2", blocks("Wrong currency"));
        desk.report(found).await;
        desk.send_back(&two).await.unwrap();
        desk.carry(on);
        let submission = desk.submission(MOVED, THIRD, dev()).await;
        desk.host(HostStep::Submit(submission)).await.unwrap();
        assert_eq!(desk.verdict().await.since, on.then_some(two));
    }
}

/// It doesn't say under which rules the version before had been read.
#[tokio::test]
async fn a_round_of_an_earlier_boki_that_read_only_a_part_does_not_count() {
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().incremental_review = true;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", blocks("Wrong currency")).await;
    desk.send_back(&one).await.unwrap();
    let two = desk.verified(SECOND).await;
    let said = desk.review(&two, "r2", passes()).await;
    assert_eq!(desk.scopes().await.last(), Some(&Some(one)));
    assert_eq!(desk.stage().await, Stage::ToAccept);

    let task = desk.facts.task.id.clone();
    let mut rows = vec![];
    for n in 1..=desk.seen().await.record {
        let (area, key) = ("boki.task_evidence", format!("{task}/{n}"));
        let row = desk.store.load_row(&tenant(), area, &key).await.unwrap();
        let mut body: serde_json::Value = serde_json::from_str(&row.unwrap().value).unwrap();
        if body["entry"]["kind"] != "asked" {
            continue;
        }
        body["format"] = json!(1);
        let entry = body["entry"].as_object_mut().unwrap();
        entry.remove("incremental_policy").unwrap();
        rows.push(RowChange {
            area: area.into(),
            key,
            expected: Some(1),
            body: body.to_string(),
            places: vec![place(&task, n)],
            ..RowChange::default()
        });
    }
    assert_eq!(rows.len(), 2);
    write_rows(&*desk.store, &tenant(), vec![], rows)
        .await
        .unwrap();
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &said), Worth::CoverageUnknown);
    assert!(!verdict.allows(Step::Accept) && verdict.allows(Step::AskReview));
}

#[tokio::test]
async fn a_version_that_passed_with_a_review_from_before_uses_up_no_round() {
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().reviews = Some(needed(2));
    desk.carry(true);
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", blocks("Wrong currency")).await;
    desk.send_back(&one).await.unwrap();
    // In round 2 one passes, and one is gone without an answer.
    let two = desk.verified(SECOND).await;
    let both = vec![seat("r2", reader()), seat("r3", second_reader())];
    desk.ask(&two, both).await.unwrap();
    desk.report(answer(&two, reader(), "r2", passes())).await;
    desk.report(evidence(
        &two,
        By::Boki,
        100,
        Fact::Review {
            review: "r3".into(),
            full_input: false,
            opinion: Opinion::Ended,
        },
    ))
    .await;
    assert_eq!(desk.verdict().await.round, Some(2));
    // The other one reads it on the new base.
    let three = desk.rebase(&two, MOVED, THIRD, true).await.unwrap().id;
    desk.report(check(&three, 100, Outcome::Passed)).await;
    let fresh = vec![seat("r4", second_reader())];
    desk.ask(&three, fresh).await.unwrap();
    let fresh = answer(&three, second_reader(), "r4", passes());
    desk.report(fresh).await;
    assert_eq!(desk.stage().await, Stage::ToAccept);

    // Everybody has passed it, so another change begins with round 1 and all of the work.
    let four = desk.rebase(&three, AGAIN, FOURTH, false).await.unwrap().id;
    desk.report(check(&four, 100, Outcome::Passed)).await;
    desk.review(&four, "r5", blocks("Rounded wrong")).await;
    let verdict = desk.verdict().await;
    assert_eq!((verdict.stage, verdict.round), (Stage::InReview, Some(1)));
    assert_eq!(verdict.steps, [Step::SendBack]);
    assert_eq!(desk.scopes().await.last(), Some(&None));
}

#[tokio::test]
async fn a_review_is_carried_over_only_for_the_same_change_and_where_the_project_allows_it() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    let passed = desk.review(&one, "r1", passes()).await;
    let carried = |verdict: &Verdict| match &verdict.candidate.as_ref().unwrap().origin {
        Origin::Rebase { carried, .. } => carried.clone(),
        Origin::Run => panic!("nobody worked on it"),
    };
    desk.carry(true);
    let two = desk.rebase(&one, MOVED, SECOND, true).await.unwrap().id;
    let verdict = desk.verdict().await;
    let kept = Carried {
        patch: "sha256:patch".into(),
        reviews: vec![passed.clone()],
    };
    assert_eq!(carried(&verdict), Some(kept.clone()));
    assert_eq!(worth(&verdict, &passed), Worth::Counts);
    // The checks are never carried over.
    let [Missing::Check { why, .. }] = &verdict.missing[..] else {
        panic!("{verdict:?}");
    };
    assert_eq!(*why, CheckGap::NotRun);
    desk.report(check(&two, 100, Outcome::Passed)).await;
    assert_eq!(desk.stage().await, Stage::ToAccept);

    // It is asked anew each time whether the project allows it, and what else the review needs.
    desk.carry(false);
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &passed), Worth::NotCarried);
    assert_eq!(verdict.stage, Stage::InReview);
    desk.carry(true);
    desk.facts.policy.as_mut().unwrap().valid_ms = Some(10);
    desk.facts.now = 111;
    assert_eq!(worth(&desk.verdict().await, &passed), Worth::Expired);
    desk.facts.policy.as_mut().unwrap().valid_ms = None;
    desk.facts.policy.as_mut().unwrap().reviews = Some(needed(2));
    assert_eq!(worth(&desk.verdict().await, &passed), Worth::OtherPolicy);
    desk.facts.policy = Some(policy());
    desk.carry(true);

    // From one base to the next, as long as it is the same change.
    let three = desk.rebase(&two, AGAIN, THIRD, true).await.unwrap().id;
    assert_eq!(carried(&desk.verdict().await), Some(kept));
    let four = desk.rebase(&three, FIFTH, FOURTH, false).await.unwrap().id;
    let verdict = desk.verdict().await;
    assert_eq!(carried(&verdict), None);
    assert_eq!(worth(&verdict, &passed), Worth::OtherBase);
    desk.report(check(&four, 100, Outcome::Passed)).await;
    assert_eq!(desk.stage().await, Stage::InReview);
}

#[tokio::test]
async fn a_version_that_boki_sent_back_begins_another_attempt_and_uses_up_no_round() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", passes()).await;
    let task = desk.facts.task.id.clone();
    let n = desk.seen().await.record + 1;
    let row = |area: &str, key: String, expected, body: serde_json::Value, places| RowChange {
        area: area.into(),
        key,
        expected,
        body: body.to_string(),
        places,
        ..RowChange::default()
    };
    let entry = json!({
        "format": 4, "request": "boki-1", "input": "", "at": 1,
        "entry": {
            "kind": "sent_back", "candidate": one,
            "by": { "kind": "boki", "failed": [
                { "check": "tests", "evidence": "request-2", "errors": ["sha256:error"] },
            ] },
        },
    });
    let rows = vec![
        row(
            "boki.task_evidence_head",
            task.clone(),
            Some(n - 1),
            json!({ "format": 4 }),
            vec![],
        ),
        row(
            "boki.task_evidence",
            format!("{task}/{n}"),
            None,
            entry,
            vec![place(&task, n)],
        ),
    ];
    write_rows(&*desk.store, &tenant(), vec![], rows)
        .await
        .unwrap();

    let record = desk.kept.record(&task).await.unwrap();
    let Entry::SentBack { by, .. } = &record.entries.last().unwrap().entry else {
        panic!("{record:?}");
    };
    let failed = FailedCheck {
        check: "tests".into(),
        evidence: "request-2".into(),
        errors: vec!["sha256:error".into()],
    };
    let failed = vec![failed];
    assert_eq!(*by, Sender::Boki { failed });
    let verdict = desk.verdict().await;
    assert_eq!((verdict.stage, verdict.attempt), (Stage::Working, 2));
    let two = desk.verified(SECOND).await;
    desk.review(&two, "r2", passes()).await;
    assert_eq!(desk.verdict().await.round, Some(1));
}

#[tokio::test]
async fn what_the_policy_does_not_say_is_missing() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", passes()).await;
    let waived = |ground: &str| {
        Some(Reviews::Waived {
            ground: ground.into(),
        })
    };
    let with = |change: &dyn Fn(&mut Policy)| {
        let mut policy = policy();
        change(&mut policy);
        Some(policy)
    };
    let cases = [
        (None, Missing::NoPolicy),
        (with(&|p| p.checks.clear()), Missing::NoChecks),
        (with(&|p| p.reviews = None), Missing::NoReviewRule),
        (
            with(&|p| p.reviews = Some(needed(0))),
            Missing::NoReviewRule,
        ),
        (with(&|p| p.reviews = waived(" ")), Missing::NoReviewRule),
        (
            with(&|p| p.unclear = vec!["Is this risky?".into()]),
            Missing::Unclear("Is this risky?".into()),
        ),
    ];
    for (policy, missing) in cases {
        desk.facts.policy = policy;
        let verdict = desk.verdict().await;
        assert!(verdict.missing.contains(&missing), "{verdict:?}");
        assert_eq!(verdict.stage, Stage::Verifying, "{missing:?}");
        assert!(refused(desk.accept(&one).await), "{missing:?}");
    }

    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy = with(&|p| p.reviews = waived("Only a comment"));
    desk.verified(FIRST).await;
    assert_eq!(desk.stage().await, Stage::ToAccept);
}

#[tokio::test]
async fn late_and_repeated_reports_change_nothing_now() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.submit(FIRST, dev()).await.unwrap().id;
    let old = desk.submission(BASE, SECOND, dev()).await;
    let failed = HostStep::Report(check(&one, 90, Outcome::Failed));
    let send = |step: &HostStep| {
        let (kept, facts, step) = (desk.kept.clone(), desk.facts.clone(), step.clone());
        async move { kept.host("the-report", step, &facts).await }
    };
    let first = send(&failed).await.unwrap();
    let again = send(&failed).await.unwrap();
    assert_eq!((first.revision, first.new), (2, true));
    assert_eq!((again.revision, again.new), (2, false));
    let other = send(&HostStep::Report(check(&one, 90, Outcome::Passed))).await;
    assert!(matches!(other, Err(TaskError::RequestReused)), "{other:?}");

    // Of two runs the one reported last counts, whatever the clock says.
    let passed = desk.report(check(&one, 100, Outcome::Passed)).await;
    assert_eq!(desk.stage().await, Stage::InReview);
    desk.facts.now = 95;
    let failure = desk.report(check(&one, 95, Outcome::Failed)).await;
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &passed), Worth::Replaced);
    let failed = Missing::Check {
        check: "tests".into(),
        why: CheckGap::Failed { evidence: failure },
    };
    assert!(verdict.missing.contains(&failed), "{verdict:?}");
    // But a pass that is reported late does not hide a run that failed after it.
    let older = desk.report(check(&one, 94, Outcome::Passed)).await;
    let verdict = desk.verdict().await;
    assert!(verdict.missing.contains(&failed), "{verdict:?}");
    assert_eq!(worth(&verdict, &older), Worth::Replaced);
    desk.report(check(&one, 95, Outcome::Passed)).await;
    assert_eq!(desk.stage().await, Stage::InReview);
    let to_come = HostStep::Report(check(&one, 96, Outcome::Passed));
    assert!(refused(desk.host(to_come).await));
    desk.facts.now = 100;

    // The attempt was sent back, and what it still puts up is not taken.
    desk.send_back(&one).await.unwrap();
    assert!(stale(desk.host(HostStep::Submit(old)).await));
    let two = desk.verified(SECOND).await;
    let mut behind = desk.submission(BASE, THIRD, dev()).await;
    behind.replaces = Some(one.clone());
    assert!(stale(desk.host(HostStep::Submit(behind)).await));
    desk.review(&two, "r1", passes()).await;
    let before = desk.verdict().await;
    let seen = desk.seen().await;
    desk.report(check(&one, 100, Outcome::Failed)).await;
    let after = desk.verdict().await;
    assert_eq!(after.stage, before.stage);
    assert_eq!((after.missing, after.steps), (before.missing, before.steps));

    // Nor does it disturb a press that was on its way. News about the same version does.
    let accept = UserStep::Accept {
        candidate: two.clone(),
    };
    let press = |request: &'static str, seen: Seen| {
        let (kept, facts, step) = (desk.kept.clone(), desk.facts.clone(), accept.clone());
        async move { kept.user(request, step, seen, &facts).await }
    };
    let early = Seen {
        record: seen.record - 1,
        ..seen
    };
    assert!(stale(press("too-early", early).await));
    let other_task = Seen {
        task: seen.task + 1,
        ..seen
    };
    assert!(stale(press("other-text", other_task).await));
    press("press", seen).await.unwrap();
}

#[tokio::test]
async fn a_task_that_rests_or_has_changed_takes_no_step_but_keeps_reports() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    let before = desk.facts.clone();
    let reason = String::new();
    desk.change(TaskChange::Pause { reason }).await;
    assert_eq!(desk.verdict().await.steps, []);
    assert!(refused(desk.send_back(&one).await));
    desk.report(check(&one, 100, Outcome::Failed)).await;
    // The Host read the task before it was paused.
    let paused = std::mem::replace(&mut desk.facts, before);
    assert!(stale(desk.send_back(&one).await));
    desk.facts = paused;
    desk.change(TaskChange::Cancel).await;
    assert_eq!(desk.verdict().await.steps, []);
    desk.report(check(&one, 100, Outcome::Failed)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_that_changes_at_the_same_time_is_not_acted_on() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    let task = desk.facts.task.clone();
    let row = desk.store.load_row(&tenant(), "boki.task", &task.id).await;
    // A change of the task that takes long to write, so that the press reads the task before it and
    // writes after it. It gets in only when the press did not.
    let mut rows = vec![RowChange {
        area: "boki.task".into(),
        key: task.id.clone(),
        expected: Some(task.revision),
        body: row.unwrap().unwrap().value,
        ..RowChange::default()
    }];
    rows.extend((0..20_000).map(|n| RowChange {
        area: "test.slow".into(),
        key: format!("{n}"),
        body: "{}".into(),
        ..RowChange::default()
    }));
    let record = desk.kept.record(&task.id).await.unwrap();
    let before = vec![record.checks(&task)[0].clone()];
    let other = SqliteStore::open(&desk.tmp.path().join("boki.sqlite")).unwrap();
    let change = tokio::spawn(async move { write_rows(&other, &tenant(), before, rows).await });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let press = desk.send_back(&one).await;
    match change.await.unwrap() {
        Ok(()) => assert!(stale(press)),
        Err(StoreError::Conflict) => assert!(press.is_ok()),
        Err(other) => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_review_and_an_acceptance_are_for_what_was_asked_for_then() {
    for delivery in [Some("main"), None] {
        let mut desk = Desk::new(delivery).await;
        let one = desk.verified(FIRST).await;
        let passed = desk.review(&one, "r1", passes()).await;
        desk.accept(&one).await.unwrap();
        let accepted = desk.stage().await;
        desk.edit(|brief| brief.title = "Another title".into())
            .await;
        assert_eq!(desk.stage().await, accepted);

        desk.edit(|brief| brief.criteria = vec!["In every zone".into()])
            .await;
        let verdict = desk.verdict().await;
        assert_eq!(worth(&verdict, &passed), Worth::OtherBrief);
        let lapsed = verdict.accepted.as_ref().unwrap().lapsed;
        assert_eq!(lapsed, Some(Lapse::OtherBrief));
        assert_eq!(verdict.stage, Stage::InReview);
        assert!(!verdict.allows(Step::Deliver));
        desk.review(&one, "r2", passes()).await;
        desk.accept(&one).await.unwrap();
        assert_eq!(desk.stage().await, accepted);
    }
}

#[tokio::test]
async fn an_acceptance_under_another_policy_does_not_go_out() {
    let mut desk = Desk::new(Some("main")).await;
    let waived = |ground: &str| Reviews::Waived {
        ground: ground.into(),
    };
    desk.facts.policy.as_mut().unwrap().reviews = Some(waived("Only a comment"));
    let one = desk.verified(FIRST).await;
    desk.accept(&one).await.unwrap();
    assert!(desk.verdict().await.allows(Step::Deliver));
    let lint = Fact::Check {
        check: "lint".into(),
        definition: "v1".into(),
        outcome: Outcome::Passed,
    };
    desk.report(evidence(&one, By::Boki, 100, lint)).await;
    let policy = desk.facts.policy.as_mut().unwrap();
    policy.checks.push(rule("lint", "v1"));
    let verdict = desk.verdict().await;
    assert_eq!(verdict.missing, []);
    let lapsed = verdict.accepted.as_ref().unwrap().lapsed;
    assert_eq!(lapsed, Some(Lapse::OtherPolicy));
    assert!(verdict.allows(Step::Accept) && !verdict.allows(Step::Deliver));

    // It is kept with each review, so what it is made from never changes.
    let policy = Policy {
        checks: vec![rule("tests", "v1"), rule("lint", "v1"), rule("tests", "v1")],
        reviews: Some(other_models(2)),
        valid_ms: Some(10),
        incremental_review: false,
        review_profiles: vec![],
        unclear: vec!["Is this risky?".into()],
        ..Policy::default()
    };
    let expected = "34055c29250407689bc39549236a12ad821bf6b05586b95a16fe55049b90f8f2";
    assert_eq!(policy.fingerprint(), expected);
    let mut other = policy.clone();
    other.checks = vec![rule("lint", "v1"), rule("tests", "v1")];
    other.valid_ms = None;
    other.carry_reviews = true;
    assert_eq!(other.fingerprint(), expected);
}

#[tokio::test]
async fn a_target_that_is_changed_and_changed_back_keeps_what_is_known() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", passes()).await;
    desk.accept(&one).await.unwrap();
    desk.edit(|brief| brief.delivery = Some("next".into()))
        .await;
    let other = desk.submit(FIRST, dev()).await.unwrap().id;
    assert_ne!(other, one);
    desk.edit(|brief| brief.delivery = Some("main".into()))
        .await;
    let back = desk.submit(FIRST, dev()).await.unwrap();
    assert_eq!((back.id.as_str(), back.new), (one.as_str(), true));
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::ToAccept);
    // The user has had another version in front of them since.
    let lapsed = verdict.accepted.unwrap().lapsed;
    assert_eq!(lapsed, Some(Lapse::OtherCandidate));

    // The same work in another repository is another version, whatever its host is written like.
    desk.facts.repository.host = " GitHub.com".into();
    assert_eq!(desk.stage().await, Stage::ToAccept);
    desk.facts.repository.id = 8;
    let moved = desk.submit(FIRST, dev()).await.unwrap().id;
    assert!(moved != one && moved != other);

    // Another target does not shed what the work was sent back for.
    desk.send_back(&moved).await.unwrap();
    desk.edit(|brief| brief.delivery = Some("next".into()))
        .await;
    assert!(refused(desk.submit(FIRST, dev()).await));
    let record = desk.kept.record(&desk.facts.task.id).await.unwrap();
    let mut entries = record.entries.iter();
    assert!(entries.any(|filed| matches!(
        filed.entry,
        Entry::SentBack {
            by: Sender::User,
            ..
        }
    )));
}

#[tokio::test]
async fn a_known_implementer_does_not_make_an_unattested_reviewer_available() {
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().reviews = Some(other_models(1));
    desk.facts.attests_reviewer_model = false;
    let one = desk.verified(FIRST).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::InReview);
    assert!(verdict.missing.contains(&Missing::ReviewerModelUnknown));
    assert!(!verdict.allows(Step::AskReview));
    assert!(refused(desk.ask(&one, vec![seat("r1", reader())]).await));
    desk.facts.attests_reviewer_model = true;
    desk.ask(&one, vec![seat("r1", reader())]).await.unwrap();
    desk.facts.attests_reviewer_model = false;
    let response = desk.report(answer(&one, reader(), "r1", passes())).await;
    let after = desk.verdict().await;
    assert_eq!(worth(&after, &response), Worth::NotOtherModel);
    assert!(after.missing.contains(&Missing::ReviewerModelUnknown));
    assert!(!after.allows(Step::Accept));
}

#[tokio::test]
async fn round_two_reads_everything_without_current_full_coverage() {
    for mode in [
        "not permitted",
        "no usage",
        "expired",
        "new checks",
        "new lifetime",
    ] {
        let mut desk = Desk::new(Some("main")).await;
        let policy = desk.facts.policy.as_mut().unwrap();
        policy.incremental_review = mode != "not permitted";
        policy.valid_ms = Some(10);
        let first = desk.verified(FIRST).await;
        desk.ask(&first, vec![seat("r1", reader())]).await.unwrap();
        let mut review = answer(&first, reader(), "r1", blocks("Wrong zone"));
        if mode == "no usage"
            && let Fact::Review { full_input, .. } = &mut review.fact
        {
            *full_input = false;
        }
        desk.report(review).await;
        desk.send_back(&first).await.unwrap();
        let second = desk.submit(SECOND, dev()).await.unwrap().id;
        let policy = desk.facts.policy.as_mut().unwrap();
        if mode == "new checks" {
            policy.checks.push(rule("style", "v2"));
        }
        if mode == "new lifetime" {
            policy.valid_ms = Some(60);
        }
        desk.facts.now = if mode == "expired" { 111 } else { 100 };
        let now = desk.facts.now;
        desk.report(check(&second, now, Outcome::Passed)).await;
        if mode == "new checks" {
            let mut style = check(&second, now, Outcome::Passed);
            if let Fact::Check {
                check, definition, ..
            } = &mut style.fact
            {
                *check = "style".into();
                *definition = "v2".into();
            }
            desk.report(style).await;
        }
        let verdict = desk.verdict().await;
        assert!(verdict.allows(Step::AskReview), "{mode}: {verdict:?}");
        assert_eq!(verdict.since, None, "{mode}");
        desk.review(&second, "r2", blocks("Still wrong")).await;
        let verdict = desk.verdict().await;
        assert_eq!(
            (verdict.round, verdict.stage),
            (Some(2), Stage::Blocked),
            "{mode}"
        );
    }
}

#[tokio::test]
async fn an_incremental_pass_loses_its_weight_when_earlier_coverage_expires() {
    let mut desk = Desk::new(Some("main")).await;
    let policy = desk.facts.policy.as_mut().unwrap();
    policy.incremental_review = true;
    policy.valid_ms = Some(10);
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", blocks("Wrong zone")).await;
    desk.send_back(&one).await.unwrap();
    desk.facts.now = 105;
    let two = desk.verified(SECOND).await;
    desk.ask(&two, vec![seat("r2", reader())]).await.unwrap();
    let accepted = desk.scopes().await;
    assert_eq!(accepted.last(), Some(&Some(one)));
    let mut answer = answer(&two, reader(), "r2", passes());
    answer.at = 105;
    let for_two = desk.report(answer).await;
    assert_eq!(desk.stage().await, Stage::ToAccept);
    desk.facts.now = 111;
    desk.report(check(&two, 111, Outcome::Passed)).await;
    let verdict = desk.verdict().await;
    assert_eq!(worth(&verdict, &for_two), Worth::CoverageUnknown);
    assert!(verdict.allows(Step::AskReview));
    assert!(!verdict.allows(Step::Accept));
    desk.review(&two, "r3", blocks("Still wrong")).await;
    assert_eq!(desk.verdict().await.round, Some(2));
    assert_eq!(desk.stage().await, Stage::Blocked);
}

#[tokio::test]
async fn what_another_model_can_never_review_is_said_at_once() {
    let mut desk = Desk::new(Some("main")).await;
    desk.facts.policy.as_mut().unwrap().reviews = Some(other_models(1));
    let one = desk.submit(FIRST, agent("dev", None)).await.unwrap().id;
    desk.report(check(&one, 100, Outcome::Passed)).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::InReview);
    assert!(verdict.missing.contains(&Missing::ImplementerModelUnknown));
    assert!(!verdict.allows(Step::AskReview));
    desk.facts.policy = Some(policy());
    assert!(desk.verdict().await.allows(Step::AskReview));
}

#[tokio::test]
async fn a_full_record_still_takes_what_stops_a_delivery() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", passes()).await;
    let unaccepted = desk.seen().await.record;
    // Ordinary reports up to the room that is kept.
    desk.fill(&one, 899 - unaccepted).await;
    assert!(desk.verdict().await.allows(Step::Accept));
    desk.accept(&one).await.unwrap();
    let verdict = desk.verdict().await;
    assert_eq!(verdict.steps, [Step::Deliver]);
    assert_eq!(verdict.missing, []);
    // Where not even a failure has room, nothing goes out.
    let mut closed = desk.kept.record(&desk.facts.task.id).await.unwrap();
    let more = closed.entries[4].clone();
    closed.entries.resize(999, more.clone());
    assert_eq!(decide(&closed, &desk.facts).steps, [Step::Deliver]);
    closed.entries.push(more);
    assert_eq!(decide(&closed, &desk.facts).steps, []);

    let picture = evidence(&one, By::Boki, 100, Fact::Screenshot);
    assert!(refused(desk.host(HostStep::Report(picture)).await));
    desk.report(check(&one, 100, Outcome::Failed)).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.steps, []);
    assert!(verdict.missing.contains(&Missing::RecordFull));
    desk.fill(&one, 99).await;
    let late = HostStep::Report(check(&one, 100, Outcome::Failed));
    assert!(refused(desk.host(late).await));
}

#[tokio::test]
async fn whoever_acts_on_a_verdict_can_tie_it_to_the_record() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", passes()).await;
    desk.accept(&one).await.unwrap();
    let task = desk.facts.task.id.clone();
    let claim = |key: &str| RowChange {
        area: "test.claim".into(),
        key: key.into(),
        body: "{}".into(),
        ..RowChange::default()
    };
    let store = desk.store.clone();
    let read = desk.kept.record(&task).await.unwrap();
    let send = async |read: &Record, task: &Task, key: &str| {
        let checks = read.checks(task).to_vec();
        write_rows(&*store, &tenant(), checks, vec![claim(key)]).await
    };
    send(&read, &desk.facts.task, "a").await.unwrap();
    desk.report(check(&one, 100, Outcome::Failed)).await;
    let late = send(&read, &desk.facts.task, "b").await;
    assert!(matches!(late, Err(StoreError::Conflict)));
    let read = desk.kept.record(&task).await.unwrap();
    let before = desk.facts.task.clone();
    let reason = String::new();
    desk.change(TaskChange::Pause { reason }).await;
    let paused = send(&read, &before, "c").await;
    assert!(matches!(paused, Err(StoreError::Conflict)));
}

#[tokio::test]
async fn a_report_that_makes_no_sense_is_not_kept() {
    let mut desk = Desk::new(Some("main")).await;
    let good = desk.submission(BASE, FIRST, dev()).await;
    for bad in [
        Submission {
            implementers: vec![],
            ..good.clone()
        },
        Submission {
            commit: "HEAD".into(),
            ..good
        },
    ] {
        assert!(refused(desk.host(HostStep::Submit(bad)).await));
    }
    desk.facts.policy.as_mut().unwrap().reviews = Some(needed(2));
    let one = desk.verified(FIRST).await;
    assert!(refused(desk.ask(&one, vec![]).await));
    let both = vec![seat("r1", reader()), seat("r2", second_reader())];
    desk.ask(&one, both).await.unwrap();
    // Everyone who is needed was asked.
    assert!(!desk.verdict().await.allows(Step::AskReview));

    let empty = Opinion::Blocks { findings: vec![] };
    let long = Evidence {
        limits: " ".repeat(8_001),
        ..check(&one, 100, Outcome::Passed)
    };
    for bad in [
        answer(&one, reader(), "r1", empty),
        long,
        check("candidate-of-nobody", 100, Outcome::Passed),
    ] {
        assert!(refused(desk.host(HostStep::Report(bad)).await));
    }

    // An answer about one version is none about the next, and its seat is taken for good.
    let two = desk.verified(SECOND).await;
    let mixed = answer(&two, reader(), "r1", passes());
    assert!(refused(desk.host(HostStep::Report(mixed)).await));
    let again = desk.ask(&two, vec![seat("r1", reader())]).await;
    assert!(matches!(again, Err(TaskError::RequestReused)));
}

#[tokio::test]
async fn work_that_goes_nowhere_is_finished_once_accepted() {
    let mut desk = Desk::new(None).await;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", passes()).await;
    desk.accept(&one).await.unwrap();
    assert_eq!(desk.stage().await, Stage::Finished);
    // Nothing that happens later opens it again.
    desk.facts.now = 1_000_000;
    let policy = desk.facts.policy.as_mut().unwrap();
    policy.valid_ms = Some(10);
    policy.checks = vec![rule("tests", "v2")];
    desk.report(check(&one, 101, Outcome::Failed)).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::Finished);
    assert_eq!((verdict.missing, verdict.steps), (vec![], vec![]));
    assert!(refused(desk.submit(SECOND, dev()).await));
}

#[tokio::test]
async fn what_a_newer_boki_added_is_kept_shown_and_never_passed_over() {
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    desk.review(&one, "r1", passes()).await;
    assert_eq!(desk.stage().await, Stage::ToAccept);
    let task = desk.facts.task.id.clone();
    let area = "boki.task_evidence";
    let at = desk.seen().await.record + 1;
    let key = format!("{task}/{at}");
    let body = json!({ "format": 2, "entry": { "kind": "objection" } }).to_string();
    let row = RowChange {
        area: area.into(),
        key: key.clone(),
        body: body.clone(),
        places: vec![place(&task, at)],
        ..RowChange::default()
    };
    write_rows(&*desk.store, &tenant(), vec![], vec![row])
        .await
        .unwrap();

    let record = desk.kept.record(&task).await.unwrap();
    assert_eq!(record.unread, [key.as_str()]);
    assert_eq!(record.entries.len(), 4);
    let verdict = desk.verdict().await;
    assert_eq!(verdict.missing, [Missing::OtherBoki]);
    assert_eq!(verdict.steps, []);
    let refused = desk.accept(&one).await;
    assert!(matches!(refused, Err(TaskError::OtherBoki)));
    let kept = desk.store.load_row(&tenant(), area, &key).await.unwrap();
    assert_eq!(kept.unwrap().value, body);

    // The same for the head alone.
    let mut desk = Desk::new(Some("main")).await;
    let one = desk.verified(FIRST).await;
    let head = RowChange {
        area: "boki.task_evidence_head".into(),
        key: desk.facts.task.id.clone(),
        expected: Some(2),
        body: json!({ "format": 2 }).to_string(),
        ..RowChange::default()
    };
    write_rows(&*desk.store, &tenant(), vec![], vec![head])
        .await
        .unwrap();
    let verdict = desk.verdict().await;
    assert!(verdict.missing.contains(&Missing::OtherBoki));
    let late = HostStep::Report(check(&one, 100, Outcome::Failed));
    let late = desk.host(late).await;
    assert!(matches!(late, Err(TaskError::OtherBoki)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_accepts_past_a_failure_that_comes_in_at_the_same_time() {
    for _ in 0..20 {
        let mut desk = Desk::new(Some("main")).await;
        let one = desk.verified(FIRST).await;
        desk.review(&one, "r1", passes()).await;
        let seen = desk.seen().await;
        let step = UserStep::Accept {
            candidate: one.clone(),
        };
        let failure = HostStep::Report(check(&one, 100, Outcome::Failed));
        let (kept, facts) = (desk.kept.clone(), desk.facts.clone());
        let press = tokio::spawn(async move { kept.user("press", step, seen, &facts).await });
        let (kept, facts) = (desk.kept.clone(), desk.facts.clone());
        let report = tokio::spawn(async move { kept.host("late", failure, &facts).await });
        let pressed = press.await.unwrap();
        report.await.unwrap().unwrap();
        let record = desk.kept.record(&desk.facts.task.id).await.unwrap();
        let place = |id: &str| record.entries.iter().position(|e| e.request == id);
        match pressed {
            Ok(_) => assert!(place("press") < place("late")),
            Err(TaskError::Stale) => assert_eq!(place("press"), None),
            Err(other) => panic!("{other:?}"),
        }
        let accepted = |e: &boki_app::tasks::Filed| matches!(e.entry, Entry::Accepted(_));
        assert!(record.entries.iter().filter(|e| accepted(e)).count() <= 1);
        assert!(!desk.verdict().await.allows(Step::Deliver));
    }
}
