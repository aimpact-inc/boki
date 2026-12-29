//! What is known about a task's work, and what follows from it. No Host, no agent, no `hc` and no
//! GitHub: the test tells what the Host would have checked.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use boki_app::tasks::{
    Agent, Brief, By, CheckGap, CheckRule, Entry, Evidence, EvidenceStore, Fact, Facts, Finding,
    HostStep, Kept, Missing, Opinion, Outcome, Policy, Relation, Repository, Reviews, Seat, Seen,
    Stage, Step, Submission, TaskAction, TaskChange, TaskCommand, TaskError, TaskQuery, TaskStore,
    UserStep, Verdict, Worth, decide,
};
use byok_kernel::TenantId;
use byok_store::SqliteStore;
use byok_store::runs::{Place, RowChange, RunStore as _, write_rows};
use serde_json::json;
use tempfile::TempDir;

const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MOVED: &str = "dddddddddddddddddddddddddddddddddddddddd";
const FIRST: &str = "1111111111111111111111111111111111111111";
const SECOND: &str = "2222222222222222222222222222222222222222";
const THIRD: &str = "3333333333333333333333333333333333333333";

fn tenant() -> TenantId {
    TenantId::new("tenant-boki").unwrap()
}

struct Desk {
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
    let fact = Fact::Review { review, opinion };
    evidence(candidate, By::Agent(by), 100, fact)
}

impl Desk {
    async fn new(delivery: Option<&str>) -> Self {
        let tmp = TempDir::new().unwrap();
        let folder = tmp.path().join("shop");
        std::fs::create_dir(&folder).unwrap();
        git_init(&folder, tmp.path());
        let store = Arc::new(SqliteStore::open(&tmp.path().join("boki.sqlite")).unwrap());
        let tasks = TaskStore::new(store.clone(), tenant());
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
                task: load(&store).await,
                policy: Some(policy()),
                repository: Repository {
                    host: "github.com".into(),
                    id: 7,
                },
                tip: delivery.map(|_| BASE.into()),
                now: 100,
            },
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
        let tasks = TaskStore::new(self.store.clone(), tenant());
        let command = TaskCommand { request, action };
        tasks.command(command, 1).await.unwrap();
        self.facts.task = load(&self.store).await;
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
            base: base.into(),
            commit: commit.into(),
            implementers: vec![By::Agent(by)],
        }
    }

    /// A version whose check has passed.
    async fn verified(&mut self, commit: &str) -> String {
        let candidate = self.submit(commit, dev()).await.unwrap().id;
        self.report(check(&candidate, 100, Outcome::Passed)).await;
        candidate
    }

    async fn ask(&mut self, candidate: &str, seats: Vec<Seat>) -> Result<Kept, TaskError> {
        let candidate = candidate.into();
        self.host(HostStep::Ask { candidate, seats }).await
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

/// The only task there is.
async fn load(store: &Arc<SqliteStore>) -> boki_app::tasks::Task {
    let tasks = TaskStore::new(store.clone(), tenant());
    let query = TaskQuery {
        limit: 1,
        ..TaskQuery::default()
    };
    tasks.view(query).await.unwrap().tasks.remove(0)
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
    let blocking = Missing::Blocking {
        evidence: found.clone(),
        finding: finding("Wrong day"),
    };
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
    let one = desk.verified(FIRST).await;
    desk.ask(&one, vec![seat("r1", reader())]).await.unwrap();
    // The work changes while the reviewer still reads, so the next one reads all of it.
    let two = desk.verified(SECOND).await;
    desk.review(&two, "r2", blocks("Wrong zone")).await;
    assert_eq!(desk.verdict().await.round, Some(1));
    desk.send_back(&two).await.unwrap();
    let three = desk.verified(THIRD).await;
    desk.ask(&three, vec![seat("r3", reader())]).await.unwrap();
    let four = desk.verified(BASE).await;
    desk.ask(&four, vec![seat("r4", reader())]).await.unwrap();
    // What comes in for an old version now does not number the round again.
    desk.report(answer(&three, reader(), "r3", blocks("Wrong day")))
        .await;
    assert_eq!(desk.verdict().await.round, Some(2));
    let record = desk.kept.record(&desk.facts.task.id).await.unwrap();
    let rounds: Vec<_> = record
        .rounds()
        .map(|r| (r.number, r.since.clone()))
        .collect();
    let since = Some(two);
    let expected = [(1, None), (1, None), (2, since.clone()), (2, since)];
    assert_eq!(rounds, expected);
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
    assert!(!verdict.accepted.as_ref().unwrap().holds);
    assert!(!verdict.allows(Step::Deliver) && !verdict.allows(Step::RunChecks));
    assert!(refused(desk.accept(&one).await));

    let submission = desk.submission(MOVED, SECOND, dev()).await;
    let two = desk.host(HostStep::Submit(submission)).await.unwrap().id;
    desk.report(check(&two, 100, Outcome::Passed)).await;
    desk.review(&two, "r2", passes()).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::ToAccept);
    assert!(!verdict.accepted.unwrap().holds);

    // The user now wants it somewhere else.
    let mut brief = desk.facts.task.brief.clone();
    brief.delivery = Some("next".into());
    desk.change(TaskChange::Edit(brief)).await;
    let verdict = desk.verdict().await;
    assert!(verdict.missing.contains(&Missing::OtherTarget));
    desk.facts.repository.id = 8;
    let verdict = desk.verdict().await;
    assert!(verdict.missing.contains(&Missing::OtherRepository));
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

    // Of two runs the one that ended last counts, in whatever order they are reported.
    desk.report(check(&one, 100, Outcome::Passed)).await;
    assert_eq!(desk.stage().await, Stage::InReview);
    let early = desk.report(check(&one, 95, Outcome::Failed)).await;
    let verdict = desk.verdict().await;
    assert_eq!(verdict.stage, Stage::InReview);
    assert_eq!(worth(&verdict, &early), Worth::Replaced);
    let tie = desk.report(check(&one, 100, Outcome::Failed)).await;
    let failed = Missing::Check {
        check: "tests".into(),
        why: CheckGap::Failed { evidence: tie },
    };
    assert!(desk.verdict().await.missing.contains(&failed));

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
    desk.report(check(&one, 101, Outcome::Failed)).await;
    // The Host read the task before it was paused.
    desk.facts = before;
    assert!(stale(desk.send_back(&one).await));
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
        places: vec![Place {
            index: "task".into(),
            group: task.clone(),
            at,
        }],
        ..RowChange::default()
    };
    write_rows(&*desk.store, &tenant(), vec![], vec![row])
        .await
        .unwrap();

    let record = desk.kept.record(&task).await.unwrap();
    assert_eq!(record.newer, [key.as_str()]);
    assert_eq!(record.entries.len(), 4);
    let verdict = desk.verdict().await;
    assert_eq!(verdict.missing, [Missing::NewerBoki]);
    assert_eq!(verdict.steps, []);
    let refused = desk.accept(&one).await;
    assert!(matches!(refused, Err(TaskError::NeedsNewerBoki)));
    let kept = desk.store.load_row(&tenant(), area, &key).await.unwrap();
    assert_eq!(kept.unwrap().value, body);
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
        let failure = HostStep::Report(check(&one, 101, Outcome::Failed));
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
        let accepted = |e: &boki_app::tasks::Filed| matches!(e.entry, Entry::Accepted { .. });
        assert!(record.entries.iter().filter(|e| accepted(e)).count() <= 1);
        assert!(!desk.verdict().await.allows(Step::Deliver));
    }
}
