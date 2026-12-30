//! What Boki does by itself for the tasks that the user has started: the decision as a table, and
//! then at the boundary of the Host, with real repositories and stand-ins for `hc`, GitHub and the
//! model. No test looks at a task to make something happen.
#![cfg(target_os = "macos")]

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use boki_app::board::{BoardAction, Control};
use boki_app::bridge::PersonalHostBridge;
use boki_app::managed::advance::{
    AutoStep, Before, Due, Ground, Idle, Intent, Need, Next, Place, Queue, Ready, Snapshot, Stop,
    TRIES_MAX, Waits, first, next,
};
use boki_app::managed::{Action, Phase, WorkAction};
use boki_app::tasks::{
    Acceptance, Agent, Basis, Brief, By, Candidate, Check, Consent, Delivered, Entry, Evidence,
    Fact, GitHubBinding, HostStep, Opinion, Origin, Outcome, Project, Record, Repository,
    ReviewProfile, Reviews, Round, Rules, Seat, Shown, Stage, Starts, StoredRules, Submission,
    Task, TaskAction, TaskChange, TaskDone, TaskError, TaskQuery, TaskState, decide,
};
use byok_store::SqliteStore;
use byok_store::runs::RunStore as _;
use common::shop::*;
use serde_json::{Value, json};

// --- The decision ---

const BASE: &str = "3f1c9a7e52d04b8896aa1c5f0e7d2b4c6a8f9013";
const NOW: u64 = 1_000_000;

struct Case {
    record: Vec<Entry>,
    rules: Option<Rules>,
    task: TaskState,
    tip: Option<String>,
    delivered: Delivered,
    phase: Option<Phase>,
    on: bool,
    /// How many starts are left, what comes first, and whether one more agent can work.
    queue: Option<(u32, Vec<Before>, bool)>,
    /// The same, for a repair.
    fixes: Option<(u32, Vec<Before>, bool)>,
    asked: bool,
    reading: bool,
    paused: bool,
    /// The version, or the run, that the user stopped.
    stop: Option<Stop>,
    place: Place,
    intents: Option<Vec<Intent>>,
    ready: bool,
    not_before: u64,
}

fn tests() -> Check {
    check("tests", "make test")
}

fn style() -> Check {
    check("style", "make style")
}

fn result(check: &Check, outcome: Outcome) -> Entry {
    Entry::Evidence(Evidence {
        candidate: "v1".into(),
        fact: Fact::Check {
            check: check.name.clone(),
            definition: check.definition(),
            outcome,
        },
        by: By::Boki,
        covers: check.command.clone(),
        limits: String::new(),
        at: NOW - 10,
        artifact: "/a.log".into(),
    })
}

/// Another version. `None`: Boki put the first one on another base.
fn moved(id: &str, by: Option<&str>) -> Entry {
    let Entry::Candidate(mut version) = Case::new().record.remove(0) else {
        unreachable!()
    };
    version.id = id.into();
    if by.is_none() {
        version.origin = Origin::Rebase {
            of: "v1".into(),
            carried: None,
        };
    }
    version.implementers = vec![by.map_or(By::Boki, |run| {
        By::Agent(Agent {
            id: "boki".into(),
            run: run.into(),
            model: None,
        })
    })];
    Entry::Candidate(version)
}

fn stop(candidate: Option<&str>, run: Option<&str>) -> Option<Stop> {
    Some(Stop {
        candidate: candidate.map(Into::into),
        run: run.map(Into::into),
    })
}

fn step(check: &Check) -> AutoStep {
    AutoStep::Check {
        check: check.name.clone(),
        definition: check.definition(),
    }
}

/// The `n`th intent of a check, at that place of the record.
fn intent(check: &Check, n: u64) -> Intent {
    Intent {
        task: "task".into(),
        project: "shop".into(),
        candidate: Some("v1".into()),
        record: n,
        step: step(check),
        ground: Ground::NotRun,
        at: n,
        request: format!("check-{}-{n}", check.name),
    }
}

impl Case {
    /// A version that nothing was checked of, in a project that is switched on.
    fn new() -> Self {
        Self {
            record: vec![Entry::Candidate(Candidate {
                id: "v1".into(),
                repository: Repository {
                    host: "github.com".into(),
                    id: 42,
                },
                base: BASE.into(),
                commit: "1b7e2d91c4f05a63d8e1f2a7b9c0d4e5f6a78123".into(),
                target: Some("main".into()),
                implementers: vec![By::Agent(Agent {
                    id: "boki".into(),
                    run: "run".into(),
                    model: None,
                })],
                origin: Origin::Run,
                limits: String::new(),
            })],
            rules: Some(Rules {
                checks: vec![tests(), style()],
                reviews: Some(Reviews::Needed {
                    count: 1,
                    other_model: false,
                }),
                valid_ms: Some(1_000),
                revision: 1,
                ..Rules::default()
            }),
            task: TaskState::Todo,
            tip: Some(BASE.into()),
            delivered: Delivered::No,
            phase: Some(Phase::Ended),
            on: true,
            queue: None,
            fixes: None,
            asked: false,
            reading: false,
            paused: false,
            stop: None,
            place: Place::Free,
            intents: Some(vec![]),
            ready: true,
            not_before: 0,
        }
    }

    fn with(mut self, more: impl IntoIterator<Item = Entry>) -> Self {
        self.record.extend(more);
        self
    }

    fn having(mut self, change: impl FnOnce(&mut Self)) -> Self {
        change(&mut self);
        self
    }

    fn checked(self) -> Self {
        self.with([tests(), style()].map(|it| result(&it, Outcome::Passed)))
    }

    fn basis(&self) -> Basis {
        let filed = |(n, entry): (usize, &Entry)| {
            let filed = json!({"request": format!("e{n}"), "input": "", "at": 1, "entry": entry});
            serde_json::from_value(filed).unwrap()
        };
        let mut record = Record::default();
        record.entries = self.record.iter().enumerate().map(filed).collect();
        Basis {
            task: Task {
                id: "task".into(),
                project: "shop".into(),
                brief: Brief {
                    title: "Task".into(),
                    delivery: Some("main".into()),
                    ..Brief::default()
                },
                source: None,
                parent: None,
                dependencies: Default::default(),
                order: 1,
                state: self.task,
                pause_reason: String::new(),
                created_at: 1,
                updated_at: 1,
                revision: 1,
            },
            project: Project {
                id: "shop".into(),
                root: "/shop".into(),
                common_dir: "/shop/.git".into(),
                binding: Some(GitHubBinding {
                    host: "github.com".into(),
                    account_id: 17,
                    repository_id: 42,
                    full_name: "sample/shop".into(),
                    remote: "origin".into(),
                    base_sha: BASE.into(),
                }),
                target: Some("main".into()),
                core_id: None,
                created_at: 1,
                revision: 1,
            },
            rules: self
                .rules
                .clone()
                .map_or(StoredRules::None, StoredRules::Rules),
            record,
        }
    }

    fn asked(self, answer: Option<Opinion>) -> Self {
        let facts = self.basis().facts(None, NOW).unwrap();
        let round = Entry::Asked(Round {
            candidate: "v1".into(),
            since: None,
            incremental_policy: None,
            policy: facts.policy.as_ref().unwrap().fingerprint(),
            brief: facts.brief(),
            count: 1,
            other_model: false,
            seats: vec![Seat {
                id: "seat".into(),
                reviewer: "boki/reviewer-1".into(),
                model: None,
                input: "all".into(),
            }],
        });
        let answer = answer.map(|opinion| {
            Entry::Evidence(Evidence {
                candidate: "v1".into(),
                fact: Fact::Review {
                    review: "seat".into(),
                    full_input: opinion != Opinion::Ended,
                    opinion,
                },
                by: By::Agent(Agent {
                    id: "boki/reviewer-1".into(),
                    run: "seat".into(),
                    model: None,
                }),
                covers: "all".into(),
                limits: String::new(),
                at: NOW - 10,
                artifact: "/a.txt".into(),
            })
        });
        self.with([round]).with(answer)
    }

    fn next(&self) -> Next {
        let basis = self.basis();
        let mut facts = basis.facts(self.tip.clone(), NOW).unwrap();
        facts.delivered = self.delivered;
        fn queue((left, before, has_room): &(u32, Vec<Before>, bool)) -> Queue<'_> {
            Queue {
                left: *left,
                before,
                has_room: *has_room,
            }
        }
        next(&Snapshot {
            basis: &basis,
            verdict: &decide(&basis.record, &facts),
            phase: self.phase,
            on: self.on,
            queue: self.queue.as_ref().map(queue),
            fixes: self.fixes.as_ref().map(queue),
            asked: self.asked,
            reading: self.reading,
            paused: self.paused,
            stop: self.stop.as_ref(),
            thread: self.phase.map(|_| "run"),
            place: self.place.clone(),
            intents: self.intents.as_deref(),
            ready: self.ready,
            not_before: self.not_before,
            now: NOW,
        })
    }
}

fn due(check: &Check, ground: Ground, attempt: usize) -> Due {
    Due {
        step: step(check),
        ground,
        attempt,
    }
}

#[test]
fn one_decision_for_every_state_of_a_task() {
    use Next::{NeedsYou, Nothing, Now, Runs, Waits as Waiting};
    let new = Case::new;
    let first = || due(&tests(), Ground::NotRun, 1);
    let costs = |step| NeedsYou(Some(step), Need::CostsModel);
    let you = |need| NeedsYou(None, need);
    let blocks = || Opinion::Blocks {
        findings: vec![
            serde_json::from_value(json!({
                "problem": "It rounds down.", "evidence": "a.rs:1", "advice": "Round up.",
            }))
            .unwrap(),
        ],
    };
    let passes = || Opinion::Passes { remarks: vec![] };
    let boki = |request: &str| Place::Boki {
        request: request.into(),
    };
    // This record says that it is at 0, so an intent of 0 is for the record as it is.
    let tries = |checks: &[(&Check, u64)]| {
        let all = checks.iter().map(|(check, n)| intent(check, *n));
        Some(all.collect::<Vec<_>>())
    };
    let unfinished = || new().with([result(&tests(), Outcome::Unfinished)]);
    let mut other = tests();
    other.command = "make all".into();
    let old = Rules {
        checks: vec![other.clone()],
        ..new().rules.unwrap()
    };

    let cases: Vec<(&str, Case, Next)> = vec![
        ("a new version", new(), Now(first())),
        ("off", new().having(|it| it.on = false), Nothing(Idle::Off)),
        (
            "everything is held back",
            new().having(|it| it.paused = true),
            Nothing(Idle::AllPaused),
        ),
        (
            "the task is paused",
            new().having(|it| it.task = TaskState::Paused),
            Nothing(Idle::TaskPaused),
        ),
        (
            "cancelled",
            new().having(|it| it.task = TaskState::Cancelled),
            Nothing(Idle::Cancelled),
        ),
        (
            "the agent works",
            new().having(|it| it.phase = Some(Phase::Running)),
            Nothing(Idle::Running),
        ),
        (
            "nobody has started it",
            new().having(|it| (it.record, it.phase) = (vec![], None)),
            costs(AutoStep::Run),
        ),
        (
            "the run failed",
            new().having(|it| (it.record, it.phase) = (vec![], Some(Phase::Failed))),
            costs(AutoStep::Run),
        ),
        (
            "the user stopped the run",
            new().having(|it| (it.record, it.phase) = (vec![], Some(Phase::Stopped))),
            NeedsYou(Some(AutoStep::Run), Need::Stopped),
        ),
        (
            "the version of a run is held",
            new().having(|it| (it.record, it.phase) = (vec![], Some(Phase::Held))),
            you(Need::Look),
        ),
        // What was stopped is only for the user, also when the run made a version after all.
        (
            "stopped",
            new().having(|it| it.stop = stop(Some("v1"), None)),
            NeedsYou(Some(step(&tests())), Need::Stopped),
        ),
        (
            "the run was stopped",
            new().having(|it| it.stop = stop(None, Some("run"))),
            NeedsYou(Some(step(&tests())), Need::Stopped),
        ),
        (
            "an earlier run was stopped",
            new().having(|it| it.stop = stop(None, Some("before"))),
            Now(first()),
        ),
        // Boki alone put the version on another base. No run made it, and it is a new one to check.
        (
            "on another base",
            new().checked().with([moved("v2", None)]),
            Now(first()),
        ),
        (
            "on another base, and no run is known",
            new()
                .checked()
                .with([moved("v2", None)])
                .having(|it| it.phase = None),
            Now(first()),
        ),
        (
            "stopped, and then twice on another base",
            new()
                .with([moved("v2", None), moved("v3", None)])
                .having(|it| it.stop = stop(Some("v1"), None)),
            NeedsYou(Some(step(&tests())), Need::Stopped),
        ),
        (
            "the run was stopped, and its version is on another base",
            new()
                .with([moved("v2", None)])
                .having(|it| it.stop = stop(None, Some("run"))),
            NeedsYou(Some(step(&tests())), Need::Stopped),
        ),
        (
            "stopped, and then a run made another one",
            new()
                .with([moved("v2", Some("next"))])
                .having(|it| it.stop = stop(Some("v1"), None)),
            Now(first()),
        ),
        // Occupancy.
        (
            "another check runs",
            new().having(|it| it.place = Place::Other),
            Waiting(first(), Waits::Turn),
        ),
        (
            "the user has pressed",
            new().having(|it| it.place = Place::User),
            Nothing(Idle::Checking),
        ),
        (
            "Boki does it already, and goes on though it was switched off",
            new().having(|it| {
                it.intents = tries(&[(&tests(), 1)]);
                it.place = boki("check-tests-1");
                (it.on, it.paused) = (false, true);
            }),
            Runs {
                step: step(&tests()),
                attempt: 1,
            },
        ),
        // Access, and the clock.
        (
            "hc or GitHub is gone",
            new().having(|it| it.ready = false),
            Waiting(first(), Waits::Access),
        ),
        (
            "it could not begin just now",
            new().having(|it| it.not_before = NOW + 1),
            Waiting(first(), Waits::Until(NOW + 1)),
        ),
        (
            "it is time to try again",
            new().having(|it| it.not_before = NOW),
            Now(first()),
        ),
        // Results.
        (
            "the next check",
            new().with([result(&tests(), Outcome::Passed)]),
            Now(due(&style(), Ground::NotRun, 1)),
        ),
        (
            "a failure keeps the others from nothing",
            new().with([result(&tests(), Outcome::Failed)]),
            Now(due(&style(), Ground::NotRun, 1)),
        ),
        (
            "a failure is not tried again",
            new().with([
                result(&tests(), Outcome::Failed),
                result(&style(), Outcome::Passed),
            ]),
            costs(AutoStep::SendBack),
        ),
        (
            "one that didn’t finish lets the others go first",
            unfinished(),
            Now(due(&style(), Ground::NotRun, 1)),
        ),
        (
            "then it is tried again, and only its own attempts count",
            unfinished()
                .with([result(&style(), Outcome::Passed)])
                .having(|it| it.intents = tries(&[(&tests(), 1), (&style(), 2)])),
            Now(due(&tests(), Ground::Unfinished, 2)),
        ),
        (
            "but not for ever",
            unfinished()
                .with([result(&style(), Outcome::Passed)])
                .having(|it| {
                    it.intents = tries(&[(&tests(), 1), (&tests(), 2), (&tests(), 3)]);
                }),
            NeedsYou(Some(step(&tests())), Need::Tries),
        ),
        (
            "the same intent is for once",
            unfinished()
                .with([result(&style(), Outcome::Passed)])
                .having(|it| it.intents = tries(&[(&tests(), 0)])),
            NeedsYou(Some(step(&tests())), Need::Unkept),
        ),
        (
            "the check is another one now, with attempts of its own",
            new()
                .with([result(&tests(), Outcome::Passed)])
                .having(|it| {
                    it.rules = Some(old);
                    it.intents = tries(&[(&tests(), 0), (&tests(), 1), (&tests(), 2)]);
                }),
            Now(due(&other, Ground::OtherDefinition, 1)),
        ),
        (
            "a pass that is too old",
            new()
                .checked()
                .having(|it| it.rules.as_mut().unwrap().valid_ms = Some(5)),
            you(Need::Expired),
        ),
        // Nothing for Boki.
        (
            "no rules",
            new().having(|it| it.rules = None),
            you(Need::Rules),
        ),
        (
            "the branch has moved",
            new().having(|it| it.tip = Some("9".repeat(40))),
            you(Need::Target),
        ),
        (
            "part of it is of another Boki",
            new().having(|it| it.intents = None),
            you(Need::OtherBoki),
        ),
        (
            "a review is missing",
            new().checked(),
            costs(AutoStep::AskReviews),
        ),
        (
            "a reviewer reads",
            new().checked().asked(None),
            Nothing(Idle::Reviewing),
        ),
        (
            "a reviewer wants changes",
            new().checked().asked(Some(blocks())),
            costs(AutoStep::SendBack),
        ),
        (
            "all is there",
            new().checked().asked(Some(passes())),
            you(Need::Accept),
        ),
    ];
    for (name, case, expected) in cases {
        assert_eq!(case.next(), expected, "{name}");
    }

    let accepted = || {
        let case = new().checked().asked(Some(passes()));
        let facts = case.basis().facts(None, NOW).unwrap();
        case.with([Entry::Accepted(Acceptance {
            candidate: "v1".into(),
            policy: facts.policy.as_ref().unwrap().fingerprint(),
            brief: facts.brief(),
        })])
    };
    assert_eq!(accepted().next(), you(Need::Merge));
    for (delivered, idle) in [
        (Delivered::Unsettled, Idle::Merging),
        (Delivered::Yes, Idle::Done),
    ] {
        let case = accepted().having(|it| it.delivered = delivered);
        assert_eq!(case.next(), Nothing(idle));
    }
}

#[test]
fn a_queued_task_starts_only_when_all_that_it_needs_is_there() {
    use Next::{NeedsYou, Nothing, Now, Waits as Waiting};
    let before = |is_gone| {
        vec![Before {
            title: "first".into(),
            is_gone,
        }]
    };
    // The checks of the project are not switched on: that is another consent.
    let queued = || {
        Case::new().having(|it| {
            (it.record, it.phase, it.on) = (vec![], None, false);
            it.queue = Some((1, vec![], true));
        })
    };
    let run = || Due {
        step: AutoStep::Run,
        ground: Ground::Queued,
        attempt: 1,
    };
    let needs = |why| NeedsYou(Some(AutoStep::Run), why);
    let cases: Vec<(&str, Case, Next)> = vec![
        ("its turn", queued(), Now(run())),
        (
            "a run before failed, and then the user queued it",
            queued().having(|it| it.phase = Some(Phase::Failed)),
            Now(run()),
        ),
        (
            "they stopped a run before that",
            queued().having(|it| {
                it.phase = Some(Phase::Stopped);
                it.stop = stop(None, Some("run"));
            }),
            Now(run()),
        ),
        (
            "no start is left",
            queued().having(|it| it.queue = Some((0, vec![], true))),
            needs(Need::Starts),
        ),
        (
            "another task comes first",
            queued().having(|it| it.queue = Some((1, before(false), true))),
            Waiting(run(), Waits::Tasks),
        ),
        (
            "what comes first was cancelled",
            queued().having(|it| it.queue = Some((1, before(true), true))),
            needs(Need::Before),
        ),
        (
            "as many agents work as can",
            queued().having(|it| it.queue = Some((1, vec![], false))),
            Waiting(run(), Waits::Agent),
        ),
        (
            "GitHub is away",
            queued().having(|it| it.ready = false),
            Waiting(run(), Waits::Access),
        ),
        (
            "it could not begin",
            queued().having(|it| it.not_before = NOW + 1),
            Waiting(run(), Waits::Until(NOW + 1)),
        ),
        (
            "everything is held back",
            queued().having(|it| it.paused = true),
            Nothing(Idle::AllPaused),
        ),
        (
            "the task is paused",
            queued().having(|it| it.task = TaskState::Paused),
            Nothing(Idle::TaskPaused),
        ),
        (
            "its agent works",
            queued().having(|it| it.phase = Some(Phase::Running)),
            Nothing(Idle::Running),
        ),
        (
            "its agent works, and that has used up the place in the queue",
            queued().having(|it| (it.queue, it.phase) = (None, Some(Phase::Running))),
            Nothing(Idle::Running),
        ),
        (
            "nobody queued it",
            queued().having(|it| it.queue = None),
            Nothing(Idle::Off),
        ),
    ];
    for (name, case, expected) in cases {
        assert_eq!(case.next(), expected, "{name}");
    }
}

#[test]
fn a_repair_needs_a_clear_failure_and_the_second_one_that_it_gets_better() {
    use Next::{NeedsYou, Nothing, Now, Waits as Waiting};
    let of = |check: &Check, version: &str, outcome| {
        let Entry::Evidence(mut it) = result(check, outcome) else {
            unreachable!()
        };
        it.candidate = version.into();
        Entry::Evidence(it)
    };
    let back = |version: &str, failed: &[&Check]| -> Entry {
        let failed = failed
            .iter()
            .map(|it| json!({"check": it.name, "evidence": "e1", "errors": [it.definition()]}));
        let by = json!({"kind": "boki", "failed": failed.collect::<Vec<_>>()});
        let entry = json!({"kind": "sent_back", "candidate": version, "by": by});
        serde_json::from_value(entry).unwrap()
    };
    let (good, bad) = (Outcome::Passed, Outcome::Failed);
    let both = |version: &str, one, two| [of(&tests(), version, one), of(&style(), version, two)];
    let may = |case: Case| case.having(|it| it.fixes = Some((1, vec![], true)));
    let failed = || may(Case::new().with(both("v1", bad, good)));
    let (docs, named) = (check("docs", "make docs"), check("unit", "make test"));
    // The second version, after a repair because of `before`.
    let again = |before: &[&Check], one, two| {
        let case = Case::new().with([back("v1", before), moved("v2", Some("run"))]);
        may(case.with(both("v2", one, two)))
    };
    let due = |attempt| Due {
        step: AutoStep::SendBack,
        ground: Ground::Failed,
        attempt,
    };
    let needs = |why| NeedsYou(Some(AutoStep::SendBack), why);
    let first = |is_gone| {
        vec![Before {
            title: "first".into(),
            is_gone,
        }]
    };
    let cases: Vec<(&str, Case, Next)> = vec![
        ("a check failed", failed(), Now(due(1))),
        (
            "nobody has allowed it",
            failed().having(|it| it.fixes = None),
            needs(Need::CostsModel),
        ),
        (
            "checks don’t run by themselves",
            failed().having(|it| it.on = false),
            Nothing(Idle::Off),
        ),
        (
            "another check has no result yet",
            may(Case::new().with([result(&tests(), bad)])),
            Now(self::due(&style(), Ground::NotRun, 1)),
        ),
        (
            "another check never finished",
            may(Case::new().with(both("v1", bad, Outcome::Unfinished))).having(|it| {
                it.intents = Some((1..=3).map(|n| intent(&style(), n)).collect());
            }),
            NeedsYou(Some(step(&style())), Need::Tries),
        ),
        (
            "the user stopped it",
            failed().having(|it| it.stop = stop(Some("v1"), None)),
            needs(Need::Stopped),
        ),
        (
            "a review has no answer, and nobody is there any more to bring one",
            failed().asked(None),
            Now(due(1)),
        ),
        (
            "a reviewer still reads another version",
            failed().having(|it| it.reading = true),
            Nothing(Idle::Reviewing),
        ),
        (
            "the user has asked for the checks again",
            failed().having(|it| it.asked = true),
            Nothing(Idle::Checking),
        ),
        (
            "the pass of another check is too old",
            failed().having(|it| it.rules.as_mut().unwrap().valid_ms = Some(5)),
            NeedsYou(None, Need::Expired),
        ),
        (
            "there is no room for another version",
            failed().with((0..895).map(|_| of(&style(), "v1", bad)).chain([of(
                &style(),
                "v1",
                good,
            )])),
            NeedsYou(None, Need::RecordFull),
        ),
        (
            "no start is left",
            failed().having(|it| it.fixes = Some((0, vec![], true))),
            needs(Need::Starts),
        ),
        (
            "as many agents work as can",
            failed().having(|it| it.fixes = Some((1, vec![], false))),
            Waiting(due(1), Waits::Agent),
        ),
        (
            "another task comes first",
            failed().having(|it| it.fixes = Some((1, first(false), true))),
            Waiting(due(1), Waits::Tasks),
        ),
        (
            "what comes first was cancelled",
            failed().having(|it| it.fixes = Some((1, first(true), true))),
            needs(Need::Before),
        ),
        (
            "everything is held back",
            failed().having(|it| it.paused = true),
            Nothing(Idle::AllPaused),
        ),
        (
            "the old error is gone, and another one shows",
            again(&[&tests()], good, bad),
            Now(due(2)),
        ),
        (
            "one of two is left",
            again(&[&tests(), &style()], bad, good),
            Now(due(2)),
        ),
        (
            "the same error",
            again(&[&tests()], bad, good),
            needs(Need::NoBetter),
        ),
        (
            "more errors",
            again(&[&tests()], bad, bad),
            needs(Need::NoBetter),
        ),
        (
            "the old error is gone, and two others show",
            again(&[&tests()], good, bad)
                .with([of(&docs, "v2", bad)])
                .having(|it| it.rules.as_mut().unwrap().checks.push(docs.clone())),
            needs(Need::NoBetter),
        ),
        (
            "the check that failed has another name now",
            again(&[&named], bad, good),
            needs(Need::NoBetter),
        ),
        (
            "two repairs are all",
            may(Case::new()
                .with([back("v1", &[&tests()]), moved("v2", Some("run"))])
                .with([back("v2", &[&style()]), moved("v3", Some("run"))])
                .with(both("v3", bad, good))),
            needs(Need::Fixes),
        ),
    ];
    for (name, case, expected) in cases {
        assert_eq!(case.next(), expected, "{name}");
    }
}

#[test]
fn half_done_work_comes_first_and_then_the_project_that_waited_longest() {
    let ready = |task: &str, is_begun, served, since| Ready {
        task: task.into(),
        project: "any".into(),
        is_begun,
        since,
        served,
    };
    let all = [
        ready("late", false, 0, 9),
        ready("served", false, 5, 1),
        ready("early", false, 0, 3),
        ready("half", true, 7, 8),
    ];
    let mut left = all.to_vec();
    let mut order = vec![];
    while let Some(at) = first(&left) {
        order.push(left.remove(at).task);
    }
    assert_eq!(order, ["half", "early", "late", "served"]);
}

// --- The Host ---

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap().as_millis() as u64
}

async fn board(host: &PersonalHostBridge) -> boki_app::tasks::TaskView {
    let query = TaskQuery {
        limit: 200,
        ..TaskQuery::default()
    };
    host.tasks(query).await.unwrap()
}

/// As the page with the rules of the project sends it.
async fn automatic(
    host: &PersonalHostBridge,
    project: &str,
    revision: u64,
    on: bool,
) -> TaskAction {
    let on = match on {
        true => Some(Consent {
            project: project_of(host, project).await.revision,
            rules: rules_revision(host, project).await,
        }),
        false => None,
    };
    TaskAction::Automatic {
        project: project.into(),
        revision,
        on,
    }
}

async fn project_of(host: &PersonalHostBridge, id: &str) -> Project {
    let mut all = board(host).await.projects.into_iter();
    all.find(|it| it.id == id).unwrap()
}

async fn rules_revision(host: &PersonalHostBridge, project: &str) -> u64 {
    host.project_rules(project).await.unwrap().revision()
}

async fn switch_on(host: &PersonalHostBridge, project: &str) {
    let on = automatic(host, project, 0, true).await;
    let request = format!("on-{project}");
    assert_eq!(command(host, &request, on).await.unwrap().revision, 1);
}

async fn pause(host: &PersonalHostBridge, revision: u64, on: bool) -> TaskDone {
    let request = format!("pause-{revision}-{on}");
    let action = TaskAction::PauseAll { revision, on };
    command(host, &request, action).await.unwrap()
}

/// What this test keeps by itself is no event for Boki.
async fn look_anew(host: &PersonalHostBridge) {
    let known = board(host).await.pause.revision;
    let paused = pause(host, known, true).await;
    pause(host, paused.revision, false).await;
}

/// Only what is on record, so that nothing happens because somebody looks.
async fn record(shop: &Shop, task: &TaskDone) -> Record {
    shop.evidence().record(&task.id).await.unwrap()
}

/// Of each check that ended, its name and how, in order.
fn ended(record: &Record) -> Vec<(String, Outcome)> {
    let all = record.evidence().filter_map(|(_, it)| match &it.fact {
        Fact::Check { check, outcome, .. } => Some((check.clone(), *outcome)),
        _ => None,
    });
    all.collect()
}

/// Waits until so many checks have ended, and then a little to see that no other begins.
async fn ends(shop: &Shop, task: &TaskDone, count: usize) -> Vec<(String, Outcome)> {
    until("the checks have ended", async || {
        (ended(&record(shop, task).await).len() >= count).then_some(())
    })
    .await;
    rests().await;
    let all = ended(&record(shop, task).await);
    assert_eq!(all.len(), count, "{all:?}");
    all
}

/// Longer than anything here takes to begin.
async fn rests() {
    tokio::time::sleep(Duration::from_millis(1_200)).await;
}

/// A version of an agent, in a project where Boki does nothing by itself yet.
async fn made(
    shop: &Shop,
    host: &PersonalHostBridge,
    title: &str,
) -> (String, TaskDone, Candidate) {
    let project = shop.project(host).await;
    let calls = [makes(&format!("{title}.txt"), title)];
    let task = create(host, &project, title, Some("main"), &calls).await;
    let made = version(host, &task, Action::Start).await;
    (project, task, made)
}

fn lines(path: &Path) -> usize {
    let all = std::fs::read_to_string(path).unwrap_or_default();
    all.lines().count()
}

/// A check that says that it is there, and waits for a file.
fn waits(shop: &Shop, name: &str) -> Check {
    let root = shop.root.display();
    let line =
        format!("echo $$ >>{root}/{name}.ran; until [ -e {root}/{name}.go ]; do sleep 0.02; done");
    check(name, &line)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_run_is_checked_without_a_press_once_the_user_allows_it() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, first, _) = made(&shop, &host, "first").await;
    let ran = shop.root.join("ran");
    let good = check("good", &format!("echo >>{}", ran.display()));
    set(&host, &project, 0, vec![good, check("bad", "exit 3")]).await;
    rests().await;
    assert_eq!(ended(&record(&shop, &first).await), []);
    assert_eq!(
        look(&host, &first).await.automatic.next,
        Next::Nothing(Idle::Off)
    );
    assert!(!board(&host).await.automatic[&project].on);

    let of_a_run = shop.model.requests().len();
    switch_on(&host, &project).await;
    switch_on(&host, &project).await;
    let late = command(&host, "late", automatic(&host, &project, 0, true).await).await;
    assert!(matches!(late, Err(TaskError::Stale)), "{late:?}");
    assert!(board(&host).await.automatic[&project].on);
    let both = [
        ("good".to_owned(), Outcome::Passed),
        ("bad".to_owned(), Outcome::Failed),
    ];
    // A failure is a result. It is not tried again.
    assert_eq!(ends(&shop, &first, 2).await, both);
    let work = look(&host, &first).await;
    let costs = Next::NeedsYou(Some(AutoStep::SendBack), Need::CostsModel);
    assert_eq!(work.automatic.next, costs);
    let begun: Vec<_> = work.automatic.begun.iter().map(|it| &it.request).collect();
    let mut results = work.basis.record.evidence().map(|(id, _)| id);
    assert!(results.all(|id| begun.iter().any(|it| *it == id)));

    // From the start of an agent on nobody looks.
    let second = create(
        &host,
        &project,
        "second",
        Some("main"),
        &[makes("b.txt", "b")],
    )
    .await;
    host.manage(&second.id, second.revision, Action::Start)
        .await
        .unwrap();
    until("the version is checked", async || {
        approve(&host).await;
        (ended(&record(&shop, &second).await).len() == 2).then_some(())
    })
    .await;
    rests().await;
    assert_eq!(ended(&record(&shop, &second).await), both);
    assert_eq!(lines(&ran), 2);
    // Only the two runs that the user started have asked a model.
    assert_eq!(shop.model.requests().len(), 2 * of_a_run);
    assert_eq!(shop.model.questions(), Vec::<Value>::new());

    // By hand all is as before, and switching it on again repeats nothing.
    command(&host, "off", automatic(&host, &project, 1, false).await)
        .await
        .unwrap();
    command(&host, "again", automatic(&host, &project, 2, true).await)
        .await
        .unwrap();
    rests().await;
    assert_eq!(lines(&ran), 2);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_user_stops_stays_so_until_they_press_again() {
    let shop = Shop::new().await;
    let mut host = shop.open().await;
    let (project, task, version) = made(&shop, &host, "task").await;
    set(
        &host,
        &project,
        0,
        vec![waits(&shop, "long"), check("next", "true")],
    )
    .await;
    switch_on(&host, &project).await;
    let ran = shop.root.join("long.ran");
    until("it runs", async || (lines(&ran) == 1).then_some(())).await;
    let work = look(&host, &task).await;
    let runs = |attempt| Next::Runs {
        step: work.automatic.begun[0].step.clone(),
        attempt,
    };
    assert_eq!(work.automatic.next, runs(1));
    host.work(&task.id, WorkAction::StopChecks).await.unwrap();
    let stopped = [("long".to_owned(), Outcome::Unfinished)];
    assert_eq!(ends(&shop, &task, 1).await, stopped);
    let need = |next: &Next| matches!(next, Next::NeedsYou(Some(_), Need::Stopped));
    assert!(need(&look(&host, &task).await.automatic.next));

    host.shutdown().await;
    drop(host);
    host = shop.open().await;
    rests().await;
    assert_eq!(ended(&record(&shop, &task).await), stopped);
    assert!(need(&look(&host, &task).await.automatic.next));

    // The press runs them, and from then on Boki goes on by itself again.
    check_it(&host, &task, &version).await.unwrap();
    until("it runs", async || (lines(&ran) == 2).then_some(())).await;
    assert_eq!(
        look(&host, &task).await.automatic.next,
        Next::Nothing(Idle::Checking)
    );
    write(&shop.root.join("long.go"), "");
    ends(&shop, &task, 3).await;
    set(&host, &project, 1, vec![check("other", "true")]).await;
    let all = ends(&shop, &task, 4).await;
    assert_eq!(all[3], ("other".to_owned(), Outcome::Passed));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_version_of_a_run_that_the_user_stopped_waits_for_them() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    set(&host, &project, 0, vec![check("ok", "true")]).await;
    switch_on(&host, &project).await;
    let task = create(&host, &project, "task", Some("main"), &[runs("sleep 60")]).await;
    let run = host.manage(&task.id, task.revision, Action::Start);
    let run = run.await.unwrap().unwrap();
    until("the agent works", async || {
        (approve(&host).await > 0).then_some(())
    })
    .await;
    let stop = Action::Stop(run.generation);
    host.manage(&task.id, task.revision, stop).await.unwrap();
    until("it has stopped", async || {
        let report = inspect(&host, &task).await;
        (!report.phase.is_open()).then_some(())
    })
    .await;
    // It had made one all the same.
    let version = put_up(&shop, &host, &shop.repo, &task).await;
    pause(&host, 0, true).await;
    pause(&host, 1, false).await;
    rests().await;
    assert_eq!(ended(&record(&shop, &task).await), []);
    let next = look(&host, &task).await.automatic.next;
    let is_mine = matches!(next, Next::NeedsYou(Some(_), Need::Stopped));
    assert!(is_mine, "{next:?}");
    checked(&host, &task, &version).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_holds_back_what_is_new_and_nothing_that_runs() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, task, _) = made(&shop, &host, "task").await;
    set(
        &host,
        &project,
        0,
        vec![waits(&shop, "long"), check("next", "true")],
    )
    .await;
    switch_on(&host, &project).await;
    let ran = shop.root.join("long.ran");
    until("it runs", async || (lines(&ran) == 1).then_some(())).await;

    // Holding it back needs neither hc nor GitHub.
    let on = automatic(&host, &project, 2, true).await;
    shop.code.state("offline");
    pause(&host, 0, true).await;
    let old = TaskAction::PauseAll {
        revision: 0,
        on: false,
    };
    let old = command(&host, "old", old).await;
    assert!(matches!(old, Err(TaskError::Stale)), "{old:?}");
    command(&host, "off", automatic(&host, &project, 1, false).await)
        .await
        .unwrap();
    let on = command(&host, "on", on).await;
    assert!(matches!(on, Err(TaskError::Dependency(_))), "{on:?}");
    shop.code.state("ok");
    command(&host, "on-again", automatic(&host, &project, 2, true).await)
        .await
        .unwrap();
    assert!(board(&host).await.pause.on);

    write(&shop.root.join("long.go"), "");
    let long = ("long".to_owned(), Outcome::Passed);
    assert_eq!(ends(&shop, &task, 1).await, std::slice::from_ref(&long));
    assert_eq!(
        look(&host, &task).await.automatic.next,
        Next::Nothing(Idle::AllPaused)
    );

    // Many events at once: each check is still run once.
    let mut events = vec![];
    let revision = board(&host).await.pause.revision;
    for n in 0..20 {
        let host = host.clone();
        events.push(tokio::spawn(async move {
            let action = TaskAction::PauseAll {
                revision,
                on: false,
            };
            // Only one of them is the first.
            let _ = command(&host, &format!("resume-{n}"), action).await;
        }));
    }
    for event in events {
        event.await.unwrap();
    }
    let next = ("next".to_owned(), Outcome::Passed);
    assert_eq!(ends(&shop, &task, 2).await, [long, next]);
    assert_eq!(look(&host, &task).await.automatic.begun.len(), 2);
    host.shutdown().await;
}

fn program(path: &Path, lines: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    write(path, &format!("#!/bin/sh\n{lines}\n"));
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The other process of the test below. It is killed, and nobody presses anything in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a part of other tests"]
async fn a_host_to_be_killed() {
    let Ok(given) = std::env::var("BOKI_TEST_HOST") else {
        return;
    };
    let given: Vec<String> = serde_json::from_str(&given).unwrap();
    let path = |at: usize| Path::new(&given[at]);
    let _host = open(path(0), path(1), path(2), &given[3]).await;
    std::future::pending::<()>().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_costs_an_attempt_and_no_attempt_is_done_twice() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, task, _) = made(&shop, &host, "task").await;
    set(&host, &project, 0, vec![waits(&shop, "long")]).await;
    pause(&host, 0, true).await;
    switch_on(&host, &project).await;
    host.shutdown().await;
    drop(host);
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    let go_on = json!({"format": 1, "on": false});
    put(&store, "boki.advance_pause", "all", &go_on, &[]).await;

    // After the intent, and before there is a copy to run in.
    let (git, here) = (shop.root.join("bin/git"), shop.root.join("here"));
    let stops = format!(
        "case \"$*\" in *' worktree add '*check-*) touch {}; while kill -0 $PPID; do sleep 0.02; done; exit 1;; esac\nexec /usr/bin/git \"$@\"",
        here.display()
    );
    program(&git, &stops);
    shop.crash(&task, None, || here.exists()).await;
    std::fs::remove_file(git).unwrap();
    assert_eq!(ended(&record(&shop, &task).await), []);

    // While it runs. This one has settled the first.
    let ran = shop.root.join("long.ran");
    shop.crash(&task, None, || lines(&ran) == 1).await;
    let pid = std::fs::read_to_string(&ran).unwrap();
    let broken = ("long".to_owned(), Outcome::Unfinished);
    assert_eq!(
        ended(&record(&shop, &task).await),
        std::slice::from_ref(&broken)
    );

    write(&shop.root.join("long.go"), "");
    let host = shop.open().await;
    let passed = ("long".to_owned(), Outcome::Passed);
    let all = ends(&shop, &task, 3).await;
    assert_eq!(all, [broken.clone(), broken, passed]);
    assert!(!alive(&pid));
    assert_eq!(lines(&ran), 2);
    let automatic = look(&host, &task).await.automatic;
    let attempts = automatic.begun.iter().map(|it| automatic.attempt(it));
    assert_eq!(attempts.collect::<Vec<_>>(), [1, 2, 3]);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quitting_boki_is_not_a_stop_of_the_user() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, task, _) = made(&shop, &host, "task").await;
    set(&host, &project, 0, vec![waits(&shop, "long")]).await;
    switch_on(&host, &project).await;
    let ran = shop.root.join("long.ran");
    until("it runs", async || (lines(&ran) == 1).then_some(())).await;
    host.shutdown().await;
    drop(host);
    write(&shop.root.join("long.go"), "");
    let host = shop.open().await;
    let ended = [Outcome::Unfinished, Outcome::Passed].map(|it| ("long".to_owned(), it));
    assert_eq!(ends(&shop, &task, 2).await, ended);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_broke_off_is_settled_before_the_next_check() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, task, _) = made(&shop, &host, "task").await;
    set(&host, &project, 0, vec![check("first", "true")]).await;
    switch_on(&host, &project).await;
    ends(&shop, &task, 1).await;
    // As after an end that could not be kept.
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    let first = look(&host, &task).await.automatic.begun[0].request.clone();
    let mut open = row_of(&store, "boki.check_run", &first).await.unwrap();
    open["request"] = json!("check-lost");
    open["check"]["name"] = json!("lost");
    put(
        &store,
        "boki.check_run",
        "check-lost",
        &open,
        &[("open", "")],
    )
    .await;
    set(&host, &project, 1, vec![check("next", "true")]).await;
    let expected = [
        ("first".to_owned(), Outcome::Passed),
        ("lost".to_owned(), Outcome::Unfinished),
        ("next".to_owned(), Outcome::Passed),
    ];
    assert_eq!(ends(&shop, &task, 3).await, expected);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_that_never_finishes_uses_up_its_attempts_for_good() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, task, version) = made(&shop, &host, "task").await;
    let ran = shop.root.join("ran");
    let killed = |more: &str| {
        let line = format!("echo >>{}; kill -9 $$ {more}", ran.display());
        check("killed", &line)
    };
    set(&host, &project, 0, vec![killed("")]).await;
    switch_on(&host, &project).await;
    ends(&shop, &task, TRIES_MAX).await;
    let next = look(&host, &task).await.automatic.next;
    assert!(
        matches!(next, Next::NeedsYou(Some(_), Need::Tries)),
        "{next:?}"
    );
    host.shutdown().await;
    drop(host);

    let host = shop.open().await;
    ends(&shop, &task, TRIES_MAX).await;
    // The user can, as often as they like.
    checked(&host, &task, &version).await;
    ends(&shop, &task, TRIES_MAX + 1).await;
    assert_eq!(lines(&ran), TRIES_MAX + 1);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_that_changes_while_its_check_runs_is_checked_as_it_is_then() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, task, _) = made(&shop, &host, "task").await;
    set(&host, &project, 0, vec![waits(&shop, "one")]).await;
    switch_on(&host, &project).await;
    let ran = shop.root.join("one.ran");
    until("it runs", async || (lines(&ran) == 1).then_some(())).await;
    set(&host, &project, 1, vec![check("one", "exit 3")]).await;
    write(&shop.root.join("one.go"), "");
    let one = |outcome| ("one".to_owned(), outcome);
    let expected = [one(Outcome::Passed), one(Outcome::Failed)];
    assert_eq!(ends(&shop, &task, 2).await, expected);
    let work = look(&host, &task).await;
    let grounds: Vec<_> = work.automatic.begun.iter().map(|it| it.ground).collect();
    assert_eq!(grounds, [Ground::NotRun, Ground::OtherDefinition]);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_github_nothing_begins_and_afterwards_it_does_once() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, task, _) = made(&shop, &host, "task").await;
    set(&host, &project, 0, vec![check("ok", "true")]).await;
    pause(&host, 0, true).await;
    switch_on(&host, &project).await;
    shop.code.state("offline");
    pause(&host, 1, false).await;
    until("GitHub is missed", async || {
        shop.code.was_missed().then_some(())
    })
    .await;
    rests().await;
    // Nobody has asked again.
    assert_eq!(shop.code.misses(), 1);
    let work = look(&host, &task).await;
    let waits = matches!(work.automatic.next, Next::Waits(_, Waits::Access));
    assert!(waits, "{:?}", work.automatic.next);
    assert_eq!(work.automatic.begun, []);

    // Somebody looks whether it is back, as the window does all the time.
    shop.code.state("ok");
    board(&host).await;
    ends(&shop, &task, 1).await;
    assert_eq!(look(&host, &task).await.automatic.begun.len(), 1);

    // GitHub is there, and only this repository is not. That is tried again later, not on and on.
    pause(&host, 2, true).await;
    set(&host, &project, 1, vec![check("ok", "exit 0")]).await;
    shop.code.state("revoked");
    pause(&host, 3, false).await;
    until("the repository is missed", async || {
        (shop.code.misses() == 2).then_some(())
    })
    .await;
    rests().await;
    assert_eq!(shop.code.misses(), 2);
    let next = look(&host, &task).await.automatic.next;
    let Next::Waits(due, Waits::Until(at)) = next else {
        panic!("{next:?}");
    };
    // What could not begin is no attempt.
    assert_eq!(due.attempt, 1);
    assert!(at > now() + 30_000);
    shop.code.state("ok");
    pause(&host, 4, true).await;
    pause(&host, 5, false).await;
    ends(&shop, &task, 2).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_folder_for_the_project_takes_the_consent_away() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, task, _) = made(&shop, &host, "task").await;
    set(&host, &project, 0, vec![check("ok", "true")]).await;
    switch_on(&host, &project).await;
    ends(&shop, &task, 1).await;

    let moved = shop.root.join("moved");
    std::fs::rename(&shop.repo, &moved).unwrap();
    move_to(&host, &project, &moved).await;
    let switch = board(&host).await.automatic[&project];
    assert_eq!((switch.on, switch.revision), (false, 1));
    set(&host, &project, 1, vec![check("other", "true")]).await;
    ends(&shop, &task, 1).await;

    // The user can say it again for this folder.
    command(&host, "again", automatic(&host, &project, 1, true).await)
        .await
        .unwrap();
    ends(&shop, &task, 2).await;
    host.shutdown().await;
}

async fn move_to(host: &PersonalHostBridge, project: &str, folder: &Path) {
    let folder = folder.to_str().unwrap();
    let confirmed = host.preview_project(folder, None, None).await.unwrap();
    let rebind = TaskAction::Rebind {
        project: project.into(),
        revision: project_of(host, project).await.revision,
        confirmed,
    };
    command(host, "rebind", rebind).await.unwrap();
}

fn agent() -> By {
    By::Agent(Agent {
        id: "boki".into(),
        run: "run-1".into(),
        model: None,
    })
}

/// A version that this test made, in place of the present one.
async fn put_up(
    shop: &Shop,
    host: &PersonalHostBridge,
    folder: &Path,
    task: &TaskDone,
) -> Candidate {
    let work = look(host, task).await;
    let count = work.basis.record.entries.len();
    let base = git(folder, &["rev-parse", "HEAD"]);
    let copy = shop.root.join("elsewhere");
    let at = copy.to_str().unwrap();
    git(folder, &["worktree", "add", "-q", "--detach", at, &base]);
    write(&copy.join("new.txt"), &format!("{} {count}", task.id));
    let made = commit(&copy, "new");
    git(folder, &["worktree", "remove", "--force", at]);
    let submission = Submission {
        attempt: work.basis.record.attempt(),
        replaces: work.verdict.candidate.map(|it| it.id),
        base: base.clone(),
        commit: made,
        told: 0,
        implementers: vec![agent()],
        limits: String::new(),
    };
    let facts = work.basis.facts(None, now()).unwrap();
    let step = HostStep::Submit(submission);
    shop.evidence()
        .host(&format!("made-{count}"), step, &facts)
        .await
        .unwrap();
    look(host, task).await.verdict.candidate.unwrap()
}

/// The user commits to the target, and then puts the version there.
async fn on_new_base(
    shop: &Shop,
    host: &PersonalHostBridge,
    task: &TaskDone,
    title: &str,
) -> Candidate {
    write(&shop.repo.join(format!("{title}.txt")), title);
    let base = commit(&shop.repo, title);
    let candidate = look(host, task).await.verdict.candidate.unwrap().id;
    let action = WorkAction::Rebase { candidate };
    let work = host.work(&task.id, action).await.unwrap();
    let new = work.verdict.candidate.unwrap();
    assert!(new.is_rebased() && new.base == base);
    new
}

/// Another project with a task that has a version, and no run that Boki knows of.
async fn another(
    shop: &Shop,
    host: &PersonalHostBridge,
    n: usize,
) -> (String, TaskDone, Candidate) {
    another_to(shop, host, n, None).await
}

async fn another_to(
    shop: &Shop,
    host: &PersonalHostBridge,
    n: usize,
    branch: Option<&str>,
) -> (String, TaskDone, Candidate) {
    let folder = shop.root.join(format!("project-{n}"));
    if !folder.exists() {
        let from = shop.repo.to_str().unwrap();
        git(&shop.root, &["clone", "-q", from, folder.to_str().unwrap()]);
        shop.code.connect(&folder, "sample/shop");
    }
    let register = TaskAction::Register {
        folder: folder.to_str().unwrap().into(),
        target: None,
    };
    let project = command(host, &format!("register-{n}"), register)
        .await
        .unwrap()
        .id;
    let title = format!("task-{n}-{}", board(host).await.tasks.len());
    if let Some(branch) = branch {
        git(&folder, &["branch", branch]);
    }
    let task = create(host, &project, &title, branch, &[]).await;
    let version = put_up(shop, host, &folder, &task).await;
    (project, task, version)
}

async fn row_of(store: &SqliteStore, area: &str, key: &str) -> Option<Value> {
    let row = store.load_row(&tenant(), area, key).await.unwrap()?;
    Some(serde_json::from_str(&row.value).unwrap())
}

fn rules_of(checks: Vec<Check>, project: &str) -> TaskAction {
    TaskAction::Rules {
        project: project.into(),
        revision: 0,
        rules: Rules {
            checks,
            ..Rules::default()
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_on_a_new_base_has_attempts_of_its_own_and_a_stop_goes_with_it() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, task, _) = made(&shop, &host, "task").await;
    set(&host, &project, 0, vec![check("killed", "kill -9 $$")]).await;
    switch_on(&host, &project).await;
    ends(&shop, &task, TRIES_MAX).await;
    let need = |next: &Next, why: Need| matches!(next, Next::NeedsYou(Some(_), it) if *it == why);

    let new = on_new_base(&shop, &host, &task, "one").await;
    ends(&shop, &task, 2 * TRIES_MAX).await;
    let work = look(&host, &task).await;
    assert!(need(&work.automatic.next, Need::Tries));
    let begun = work.automatic.begun.iter();
    let its = begun.filter(|it| it.candidate.as_ref() == Some(&new.id));
    let attempts: Vec<_> = its.map(|it| work.automatic.attempt(it)).collect();
    assert_eq!(attempts, [1, 2, 3]);

    host.work(&task.id, WorkAction::StopChecks).await.unwrap();
    on_new_base(&shop, &host, &task, "two").await;
    look_anew(&host).await;
    ends(&shop, &task, 2 * TRIES_MAX).await;
    let next = look(&host, &task).await.automatic.next;
    assert!(need(&next, Need::Stopped), "{next:?}");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn from_the_run_to_the_merge_the_user_only_decides() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let ran = shop.root.join("ran");
    let line = format!("git rev-parse HEAD >>{}", ran.display());
    let rules = Rules {
        checks: vec![check("ok", &line)],
        reviews: Some(Reviews::Waived {
            ground: "Only a test".into(),
        }),
        local_delivery: vec!["main".into()],
        ..Rules::default()
    };
    let rules = TaskAction::Rules {
        project: project.clone(),
        revision: 0,
        rules,
    };
    command(&host, "rules", rules).await.unwrap();
    switch_on(&host, &project).await;
    let calls = [makes("task.txt", "task")];
    let task = create(&host, &project, "task", Some("main"), &calls).await;
    host.manage(&task.id, task.revision, Action::Start)
        .await
        .unwrap();
    until("the version is checked", async || {
        approve(&host).await;
        (ended(&record(&shop, &task).await).len() == 1).then_some(())
    })
    .await;
    let of_the_run = shop.model.requests().len();
    let work = look(&host, &task).await;
    let old = work.verdict.candidate.clone().unwrap();
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    let needs = |need| Next::NeedsYou(None, need);
    assert_eq!(work.automatic.next, needs(Need::Accept));

    write(&shop.repo.join("other.txt"), "by hand");
    let base = commit(&shop.repo, "by hand");
    assert_eq!(look(&host, &task).await.automatic.next, needs(Need::Target));
    // Nothing goes there without a press.
    look_anew(&host).await;
    ends(&shop, &task, 1).await;
    let candidate = old.id.clone();
    host.work(&task.id, WorkAction::Rebase { candidate })
        .await
        .unwrap();
    ends(&shop, &task, 2).await;
    let work = look(&host, &task).await;
    let new = work.verdict.candidate.clone().unwrap();
    assert_eq!(new.base, base);
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    assert_eq!(work.automatic.next, needs(Need::Accept));
    let checked = std::fs::read_to_string(&ran).unwrap();
    assert_eq!(checked, format!("{}\n{}\n", old.commit, new.commit));

    let done = host.work(&task.id, accept_and_merge(&work, 1)).await;
    let done = done.unwrap();
    assert_eq!(done.verdict.stage, Stage::Finished);
    assert_eq!(done.automatic.next, Next::Nothing(Idle::Done));
    assert_eq!(shop.tip(), new.commit);
    assert_eq!(shop.model.requests().len(), of_the_run);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_that_never_finishes_lets_other_projects_have_their_turn() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    pause(&host, 0, true).await;
    let order = shop.root.join("order");
    for (n, end) in [(0, "kill -9 $$"), (1, "true")] {
        let (project, ..) = another(&shop, &host, n).await;
        let line = format!("echo {n} >>{}; {end}", order.display());
        let rules = rules_of(vec![check("one", &line)], &project);
        let request = format!("rules-{n}");
        command(&host, &request, rules).await.unwrap();
        switch_on(&host, &project).await;
    }
    pause(&host, 1, false).await;
    until("all is done", async || (lines(&order) >= 4).then_some(())).await;
    rests().await;
    let ran = std::fs::read_to_string(&order).unwrap();
    assert_eq!(
        ran.split_whitespace().collect::<Vec<_>>(),
        ["0", "1", "0", "0"]
    );
    host.shutdown().await;
}

/// It takes as long as Boki waits, because nothing here tells it to look again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_could_not_begin_is_tried_again_while_an_agent_waits_for_the_user() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let busy = shop.project(&host).await;
    pause(&host, 0, true).await;
    let (project, task, _) = another(&shop, &host, 1).await;
    let rules = rules_of(vec![check("ok", "true")], &project);
    command(&host, "rules", rules).await.unwrap();
    switch_on(&host, &project).await;
    switch_on(&host, &busy).await;
    let asks = create(&host, &busy, "asks", Some("main"), &[makes("a.txt", "a")]).await;
    let start = host.manage(&asks.id, asks.revision, Action::Start);
    start.await.unwrap();
    until("the agent asks", async || {
        let asks = host.snapshot().await.unwrap().pending_approvals;
        (!asks.is_empty()).then_some(())
    })
    .await;

    shop.code.state("revoked");
    pause(&host, 1, false).await;
    until("the repository is missed", async || {
        shop.code.was_missed().then_some(())
    })
    .await;
    shop.code.state("ok");
    let passed = ("ok".to_owned(), Outcome::Passed);
    assert_eq!(ends(&shop, &task, 1).await, [passed]);
    host.shutdown().await;
}

/// Git and GitHub stand still at the call whose number is in `at`, until there is `go`, or the test
/// is over.
fn stands_still(shop: &Shop) {
    let here = shop.root.display();
    let holds = format!(
        "if [ -e {here}/at ]; then echo >>{here}/calls; \
         if [ $(wc -l <{here}/calls) -eq $(cat {here}/at) ]; then touch {here}/held; \
         until [ -e {here}/go ] || [ ! -d {here} ]; do sleep 0.02; done; fi; fi"
    );
    let git = format!("{holds}\nexec /usr/bin/git \"$@\"");
    program(&shop.root.join("bin/git"), &git);
    shop.code.hook(&holds);
}

fn stand_still_at(shop: &Shop, at: usize) {
    for file in ["calls", "held", "go"] {
        let _ = std::fs::remove_file(shop.root.join(file));
    }
    write(&shop.root.join("at"), &at.to_string());
}

/// What the user says while Boki is about to begin, at every call of Git and GitHub on the way.
async fn holds_at_every_moment(what: &str) {
    let shop = Shop::new().await;
    stands_still(&shop);
    let host = shop.open().await;
    let (project, task, version) = made(&shop, &host, "task").await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    let held = shop.root.join("held");
    let (mut switched, mut paused) = (0, 0);
    let mut moments = 0;
    for at in 1.. {
        pause(&host, paused, true).await;
        let on = automatic(&host, &project, switched, true).await;
        command(&host, &format!("on-{at}"), on).await.unwrap();
        switched += 1;
        // Something new is due.
        let new = check(&format!("c{at}"), "true");
        set(&host, &project, at as u64 - 1, vec![new]).await;
        let before = look(&host, &task).await.automatic.begun.len();
        stand_still_at(&shop, at);
        pause(&host, paused + 1, false).await;
        paused += 2;
        let begun = async || {
            let tenant = tenant();
            let all = store.places(&tenant, "boki.advance_step", "task", &task.id, None, 99);
            all.await.unwrap().len()
        };
        let is_held = until("it stands still or is past it", async || {
            let is_over = begun().await > before;
            (held.exists() || is_over).then_some(!is_over)
        })
        .await;
        if !is_held {
            write(&shop.root.join("go"), "");
            break;
        }
        match what {
            "pause" => {
                pause(&host, paused, true).await;
                paused += 1;
            }
            "switch" => {
                let off = automatic(&host, &project, switched, false).await;
                command(&host, &format!("off-{at}"), off).await.unwrap();
                switched += 1;
            }
            _ => {
                let (host, id) = (host.clone(), task.id.clone());
                tokio::spawn(async move { host.work(&id, WorkAction::StopChecks).await });
                until("the stop is stored", async || {
                    let stop = row_of(&store, "boki.advance_stop", &task.id).await?;
                    stop["candidate"].is_string().then_some(())
                })
                .await;
            }
        }
        write(&shop.root.join("go"), "");
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(begun().await, before, "{what} at call {at} of Git");
        std::fs::remove_file(shop.root.join("at")).unwrap();
        if what == "stop" {
            checked(&host, &task, &version).await;
            // After its last check the press still asks GitHub, and has the place that long.
            until("the place is free", async || {
                let again = check_it(&host, &task, &version).await;
                let busy = "Another check is still running.";
                (!matches!(again, Err(TaskError::Refused(why)) if why == busy)).then_some(())
            })
            .await;
        }
        moments += 1;
    }
    assert!(moments > 1, "{what}: {moments}");
    host.shutdown().await;
}

/// The user presses, and then stops it at every call of Git and GitHub on the way to the start and
/// to its command. `waits`: Boki runs a check of another project at the press.
async fn a_stop_holds_at_every_moment_of_a_press(waits: bool, on: bool) {
    let shop = Shop::new().await;
    stands_still(&shop);
    let host = shop.open().await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    let other = if waits {
        let (other, ..) = another(&shop, &host, 1).await;
        switch_on(&host, &other).await;
        Some(other)
    } else {
        None
    };
    let (project, task, version) = another(&shop, &host, 2).await;
    let ran = shop.root.join("ran");
    let begun = shop.root.join("begun");
    // Long enough that a stop always ends it, also on a busy computer.
    let line = format!(
        "touch {}; sleep 5; echo >>{}",
        begun.display(),
        ran.display()
    );
    let slow = check("slow", &line);
    command(&host, "rules", rules_of(vec![slow], &project))
        .await
        .unwrap();
    if on {
        // So that only the press lets it begin.
        host.work(&task.id, WorkAction::StopChecks).await.unwrap();
        switch_on(&host, &project).await;
    }
    let stop_row = async || {
        let tenant = tenant();
        let row = store.load_row(&tenant, "boki.advance_stop", &task.id);
        let row = row.await.unwrap()?;
        let stop: Value = serde_json::from_str(&row.value).unwrap();
        Some((row.revision, stop["candidate"].is_string()))
    };
    let what = format!("waits: {waits}, on: {on}");
    let mut moments = 0;
    for at in 1.. {
        let pressing = if let Some(other) = &other {
            let name = format!("long{at}");
            let rules = Rules {
                checks: vec![self::waits(&shop, &name)],
                ..Rules::default()
            };
            let rules = TaskAction::Rules {
                project: other.clone(),
                revision: at as u64 - 1,
                rules,
            };
            command(&host, &name, rules).await.unwrap();
            let runs = shop.root.join(format!("{name}.ran"));
            until("Boki runs the other", async || {
                (lines(&runs) == 1).then_some(())
            })
            .await;
            let pressed = check_it(&host, &task, &version).await.unwrap();
            assert_eq!(pressed.checks_wait, Some(Waits::Turn));
            stand_still_at(&shop, at);
            write(&shop.root.join(format!("{name}.go")), "");
            None
        } else {
            stand_still_at(&shop, at);
            let (host, id, candidate) = (host.clone(), task.id.clone(), version.id.clone());
            let press = async move { host.work(&id, WorkAction::RunChecks { candidate }).await };
            Some(tokio::spawn(press))
        };
        let is_held = until("it stands still or is past it", async || {
            let is_held = shop.root.join("held").exists();
            let has_run = lines(&ran) > 0;
            (is_held || has_run).then_some(!has_run)
        })
        .await;
        if !is_held {
            write(&shop.root.join("go"), "");
            break;
        }
        let before = stop_row().await.map_or(0, |it| it.0);
        let (stopper, id) = (host.clone(), task.id.clone());
        let stopping = tokio::spawn(async move { stopper.work(&id, WorkAction::StopChecks).await });
        until("the stop is stored", async || {
            let (revision, is_stop) = stop_row().await?;
            (revision > before && is_stop).then_some(())
        })
        .await;
        // It is told to the check right after that.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let had_begun = begun.exists();
        write(&shop.root.join("go"), "");
        stopping.await.unwrap().unwrap();
        if let Some(pressing) = pressing {
            // It may say that it was stopped.
            let _ = pressing.await.unwrap();
        }
        std::fs::remove_file(shop.root.join("at")).unwrap();
        until("nothing runs", async || {
            let work = look(&host, &task).await;
            (work.checking.is_none() && work.checks_wait.is_none()).then_some(())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(lines(&ran), 0, "{what}, at call {at}");
        // The command doesn't even begin when it had not.
        assert_eq!(begun.exists(), had_begun, "{what}, at call {at}");
        let _ = std::fs::remove_file(&begun);
        let work = look(&host, &task).await;
        assert_eq!(work.automatic.begun, [], "{what}, at call {at}");
        assert!(stop_row().await.unwrap().1, "{what}, at call {at}");
        moments += 1;
    }
    assert!(moments > 3, "{what}: {moments}");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_stop_after_a_press_holds_until_the_command_runs() {
    tokio::join!(
        a_stop_holds_at_every_moment_of_a_press(true, true),
        a_stop_holds_at_every_moment_of_a_press(true, false),
        a_stop_holds_at_every_moment_of_a_press(false, true),
    );
}

/// GitHub has the branch of one task no more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_that_cannot_begin_holds_up_no_other() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    pause(&host, 0, true).await;
    let (project, lost, _) = another_to(&shop, &host, 1, Some("old")).await;
    let (_, task, _) = another(&shop, &host, 1).await;
    let rules = rules_of(vec![check("ok", "true")], &project);
    command(&host, "rules", rules).await.unwrap();
    switch_on(&host, &project).await;
    shop.code.has_branch("old", false);
    pause(&host, 1, false).await;
    let passed = [("ok".to_owned(), Outcome::Passed)];
    assert_eq!(ends(&shop, &task, 1).await, passed);
    let next = look(&host, &lost).await.automatic.next;
    assert!(matches!(next, Next::Waits(_, Waits::Until(_))), "{next:?}");

    // GitHub has the branch, with something that the local one lacks.
    shop.code.has_branch("old", true);
    shop.code.set_sha(&"9".repeat(40));
    look_anew(&host).await;
    rests().await;
    assert_eq!(ended(&record(&shop, &lost).await), []);
    shop.code.set_sha(&shop.tip());
    look_anew(&host).await;
    assert_eq!(ends(&shop, &lost, 1).await, passed);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_without_access_is_not_checked_and_holds_up_no_other() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    pause(&host, 0, true).await;
    let folder = shop.root.join("project-1");
    let from = shop.repo.to_str().unwrap();
    git(&shop.root, &["clone", "-q", from, folder.to_str().unwrap()]);
    shop.code.connect(&folder, "sample/first");
    let mut tasks = vec![];
    for n in 1..=2 {
        let (project, task, _) = another(&shop, &host, n).await;
        let rules = rules_of(vec![check("ok", "true")], &project);
        command(&host, &format!("rules-{n}"), rules).await.unwrap();
        switch_on(&host, &project).await;
        tasks.push((project, task));
    }
    let [(first, lost), (_, task)] = &tasks[..] else {
        panic!("{tasks:?}")
    };
    shop.code.state("revoked-first");
    pause(&host, 1, false).await;
    let passed = [("ok".to_owned(), Outcome::Passed)];
    assert_eq!(ends(&shop, task, 1).await, passed);
    let marked = board(&host).await.projects_needing_verification;
    assert_eq!(marked.iter().collect::<Vec<_>>(), [first]);
    assert_eq!(ended(&record(&shop, lost).await), []);

    shop.code.state("ok");
    look_anew(&host).await;
    assert_eq!(ends(&shop, lost, 1).await, passed);
    host.shutdown().await;
}

/// GitHub loses the branch of a task while the press of the user for it waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_press_that_cannot_begin_holds_up_no_other() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (busy, ..) = another(&shop, &host, 1).await;
    let rules = rules_of(vec![waits(&shop, "long")], &busy);
    command(&host, "rules-1", rules).await.unwrap();
    let (project, lost, version) = another_to(&shop, &host, 2, Some("old")).await;
    let rules = rules_of(vec![check("mine", "true")], &project);
    command(&host, "rules-2", rules).await.unwrap();
    let (third, task, _) = another(&shop, &host, 3).await;
    let rules = rules_of(vec![check("ok", "true")], &third);
    command(&host, "rules-3", rules).await.unwrap();
    switch_on(&host, &busy).await;
    let ran = shop.root.join("long.ran");
    until("it runs", async || (lines(&ran) == 1).then_some(())).await;
    switch_on(&host, &third).await;
    check_it(&host, &lost, &version).await.unwrap();
    shop.code.has_branch("old", false);
    write(&shop.root.join("long.go"), "");
    ends(&shop, &task, 1).await;
    let wait = look(&host, &lost).await.checks_wait;
    assert!(matches!(wait, Some(Waits::Until(_))), "{wait:?}");

    let stopped = host.work(&lost.id, WorkAction::StopChecks).await.unwrap();
    assert_eq!(stopped.checks_wait, None);
    shop.code.has_branch("old", true);
    look_anew(&host).await;
    rests().await;
    assert_eq!(ended(&record(&shop, &lost).await), []);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_that_the_user_merged_is_checked_when_the_branch_went_on() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (project, task, version) = another_to(&shop, &host, 1, Some("old")).await;
    let rules = rules_of(vec![check("ok", "true")], &project);
    command(&host, "rules", rules).await.unwrap();
    let folder = shop.root.join("project-1");
    git(&folder, &["switch", "-q", "old"]);
    git(&folder, &["merge", "-q", "--ff-only", &version.commit]);
    write(&folder.join("more.txt"), "more");
    commit(&folder, "more");
    switch_on(&host, &project).await;
    let passed = ("ok".to_owned(), Outcome::Passed);
    assert_eq!(ends(&shop, &task, 1).await, [passed]);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_press_waits_through_a_failure_and_says_why_it_is_refused() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let (busy, ..) = another(&shop, &host, 1).await;
    let rules = rules_of(vec![waits(&shop, "long")], &busy);
    command(&host, "rules-1", rules).await.unwrap();
    let (project, task, version) = another_to(&shop, &host, 2, Some("old")).await;
    let rules = rules_of(vec![check("mine", "true")], &project);
    command(&host, "rules-2", rules).await.unwrap();
    switch_on(&host, &busy).await;
    let ran = shop.root.join("long.ran");
    until("it runs", async || (lines(&ran) == 1).then_some(())).await;

    // It isn't taken when GitHub has something that the local branch lacks.
    let (tip, ahead) = (shop.tip(), "9".repeat(40));
    shop.code.set_sha(&ahead);
    let why = common::shop::refused(check_it(&host, &task, &version).await);
    assert!(why.contains("behind GitHub"), "{why}");
    shop.code.set_sha(&tip);
    let work = check_it(&host, &task, &version).await.unwrap();
    assert_eq!(work.checks_wait, Some(Waits::Turn));

    // GitHub doesn't answer when its turn comes. It is tried again, and refused then.
    shop.code.state("revoked");
    write(&shop.root.join("long.go"), "");
    until("it waits longer", async || {
        let wait = look(&host, &task).await.checks_wait;
        matches!(wait, Some(Waits::Until(_))).then_some(())
    })
    .await;
    shop.code.set_sha(&ahead);
    shop.code.state("ok");
    look_anew(&host).await;
    let work = until("it is refused", async || {
        let work = look(&host, &task).await;
        work.checks_refused.is_some().then_some(work)
    })
    .await;
    assert!(work.checks_refused.unwrap().contains("behind GitHub"));
    assert_eq!(work.checks_wait, None);
    assert_eq!(ended(&record(&shop, &task).await), []);

    // It is true no more once they run, whoever begins them.
    shop.code.set_sha(&tip);
    switch_on(&host, &project).await;
    let passed = ("mine".to_owned(), Outcome::Passed);
    assert_eq!(ends(&shop, &task, 1).await, [passed]);
    assert_eq!(look(&host, &task).await.checks_refused, None);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_comes_right_after_the_end_of_a_run_counts() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    pause(&host, 0, true).await;
    let (project, task, _) = made(&shop, &host, "task").await;
    set(&host, &project, 0, vec![check("ok", "true")]).await;
    switch_on(&host, &project).await;
    let run = inspect(&host, &task).await;
    assert_eq!(run.phase, Phase::Ended);
    let stop = Action::Stop(run.generation);
    host.manage(&task.id, task.revision, stop).await.unwrap();
    pause(&host, 1, false).await;
    rests().await;
    assert_eq!(ended(&record(&shop, &task).await), []);
    let next = look(&host, &task).await.automatic.next;
    let is_mine = matches!(next, Next::NeedsYou(Some(_), Need::Stopped));
    assert!(is_mine, "{next:?}");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_that_ends_while_somebody_looks_has_its_result() {
    let shop = Shop::new().await;
    stands_still(&shop);
    let host = shop.open().await;
    let (project, task, _) = another_to(&shop, &host, 1, Some("next")).await;
    let rules = rules_of(vec![waits(&shop, "long")], &project);
    command(&host, "rules", rules).await.unwrap();
    switch_on(&host, &project).await;
    let ran = shop.root.join("long.ran");
    until("it runs", async || (lines(&ran) == 1).then_some(())).await;
    stand_still_at(&shop, 1);
    let (looker, id) = (host.clone(), task.id.clone());
    let looking = tokio::spawn(async move { looker.work(&id, WorkAction::Look).await });
    until("the look stands still", async || {
        shop.root.join("held").exists().then_some(())
    })
    .await;
    write(&shop.root.join("long.go"), "");
    ends(&shop, &task, 1).await;
    write(&shop.root.join("go"), "");
    let work = looking.await.unwrap().unwrap();
    // The project says nothing about reviews yet, and nothing else is missing.
    assert_eq!(work.automatic.next, Next::NeedsYou(None, Need::Rules));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_user_agrees_only_to_what_the_page_shows() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    set(&host, &project, 0, vec![check("ok", "true")]).await;
    let shown = automatic(&host, &project, 0, true).await;
    set(&host, &project, 1, vec![check("other", "true")]).await;
    let refused = command(&host, "old-rules", shown).await;
    assert!(matches!(refused, Err(TaskError::Refused(_))), "{refused:?}");

    let shown = automatic(&host, &project, 0, true).await;
    let moved = shop.root.join("moved");
    std::fs::rename(&shop.repo, &moved).unwrap();
    move_to(&host, &project, &moved).await;
    let refused = command(&host, "old-folder", shown).await;
    assert!(matches!(refused, Err(TaskError::Refused(_))), "{refused:?}");
    assert!(!board(&host).await.automatic[&project].on);
    switch_on(&host, &project).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn what_the_user_says_holds_until_the_very_moment_of_the_start() {
    tokio::join!(
        holds_at_every_moment("pause"),
        holds_at_every_moment("switch"),
        holds_at_every_moment("stop"),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_26_projects_one_check_runs_and_every_project_gets_its_turn() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    pause(&host, 0, true).await;

    let order = shop.root.join("order");
    let go = shop.root.join("go");
    let line = |n: usize| {
        let root = shop.root.display();
        check(
            "one",
            &format!(
                "mkdir {root}/busy || echo two at once >>{root}/order; echo {n} >>{root}/order; \
                 until [ -e {root}/go ]; do sleep 0.02; done; rmdir {root}/busy"
            ),
        )
    };
    let mut tasks = vec![];
    // The first project has three.
    for n in [0, 0, 0].into_iter().chain(1..26) {
        let (project, task, version) = another(&shop, &host, n).await;
        if host.project_rules(&project).await.unwrap() == StoredRules::None {
            let rules = Rules {
                checks: vec![line(n)],
                ..Rules::default()
            };
            let rules = TaskAction::Rules {
                project: project.clone(),
                revision: 0,
                rules,
            };
            command(&host, &format!("rules-{n}"), rules).await.unwrap();
            switch_on(&host, &project).await;
        }
        tasks.push((task, version));
    }
    pause(&host, 1, false).await;
    until("one runs", async || (lines(&order) == 1).then_some(())).await;
    rests().await;
    assert_eq!(lines(&order), 1);

    // The press of the user is next, whoever has waited longer. It also takes the turn of its
    // project away from nobody else.
    let (last, version) = tasks.last().unwrap();
    let pressed = check_it(&host, last, version).await.unwrap();
    assert!(pressed.checks_wait == Some(Waits::Turn) && pressed.checking.is_none());
    write(&go, "");
    for n in 2..=tasks.len() {
        let next = format!("the turn of number {n}");
        until(&next, async || (lines(&order) >= n).then_some(())).await;
    }
    rests().await;
    let ran = std::fs::read_to_string(&order).unwrap();
    let ran: Vec<_> = ran.lines().map(|n| n.parse::<usize>().unwrap()).collect();
    let mut expected = vec![0, 25];
    expected.extend(1..25);
    expected.extend([0, 0]);
    assert_eq!(ran, expected);
    host.shutdown().await;
}

// --- Queued tasks ---

fn service(host: &PersonalHostBridge) -> ReviewProfile {
    let mut all = host.providers().list().unwrap().into_iter().flatten();
    let found = all.find(|it| it.binding.profile_ref.as_str() == "local");
    ReviewProfile {
        name: "local".into(),
        hash: found.unwrap().binding.profile_hash.as_str().into(),
    }
}

/// Boki may start so many queued tasks of the project.
async fn allow(host: &PersonalHostBridge, project: &str, count: u32) {
    allow_with(host, project, count, false).await;
}

/// With `fixes` it may also put right what fails its checks.
async fn allow_with(host: &PersonalHostBridge, project: &str, count: u32, fixes: bool) {
    let revision = board(host).await.starts[project].revision;
    let action = TaskAction::AllowStarts {
        project: project.into(),
        revision,
        allow: Some(Starts {
            count,
            service: service(host),
            fixes,
            project: project_of(host, project).await.revision,
        }),
    };
    let request = format!("allow-{project}-{revision}");
    command(host, &request, action).await.unwrap();
}

/// As the page of the task sends it.
async fn queue(host: &PersonalHostBridge, task: &TaskDone) -> TaskAction {
    let report = host.manage(&task.id, task.revision, Action::Inspect).await;
    TaskAction::Queue {
        task: task.id.clone(),
        revision: look(host, task).await.automatic.queued.revision,
        on: Some(Shown {
            task: task.revision,
            project: look(host, task).await.basis.project.revision,
            run: report.unwrap().map_or(0, |it| it.generation),
        }),
    }
}

async fn enqueue(host: &PersonalHostBridge, task: &TaskDone) {
    let action = queue(host, task).await;
    let TaskAction::Queue { revision, .. } = &action else {
        unreachable!()
    };
    let request = format!("queue-{}-{revision}", task.id);
    command(host, &request, action).await.unwrap();
}

async fn change(host: &PersonalHostBridge, task: &mut TaskDone, change: TaskChange) {
    let action = TaskAction::Change {
        task: task.id.clone(),
        revision: task.revision,
        change,
    };
    let request = format!("change-{}-{}", task.id, task.revision);
    *task = command(host, &request, action).await.unwrap();
}

/// How many runs there are of a task, as Boki keeps them.
async fn runs_of(store: &SqliteStore, task: &TaskDone) -> u64 {
    let run = row_of(store, "boki.code_run", &task.id).await;
    run.map_or(0, |run| run["report"]["generation"].as_u64().unwrap())
}

/// Says yes to every agent, and never looks at a task.
async fn put_up_alone(shop: &Shop, host: &PersonalHostBridge, task: &TaskDone) -> Candidate {
    until("a version is there", async || {
        approve(host).await;
        record(shop, task).await.candidate().cloned()
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_task_starts_once_when_the_one_before_it_is_finished() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let rules = Rules {
        checks: vec![check("ok", "true")],
        reviews: Some(Reviews::Waived {
            ground: "small".into(),
        }),
        local_delivery: vec!["main".into()],
        ..Rules::default()
    };
    let action = TaskAction::Rules {
        project: project.clone(),
        revision: 0,
        rules,
    };
    command(&host, "rules", action).await.unwrap();
    let task = async |title: &str| {
        let calls = [makes(&format!("{title}.txt"), title)];
        create(&host, &project, title, Some("main"), &calls).await
    };
    let first = task("first").await;
    let mut second = task("second").await;
    let (alone, third) = (task("alone").await, task("third").await);
    let on = [first.id.clone()].into();
    change(&host, &mut second, TaskChange::Depend { on }).await;

    // Neither the queue nor the number is enough without the other, and nothing asks a model.
    enqueue(&host, &second).await;
    rests().await;
    let next = look(&host, &second).await.automatic.next;
    assert_eq!(
        next,
        Next::NeedsYou(Some(AutoStep::Run), Need::Starts),
        "{next:?}"
    );
    allow(&host, &project, 1).await;
    rests().await;
    let next = look(&host, &second).await.automatic.next;
    assert!(matches!(next, Next::Waits(_, Waits::Tasks)), "{next:?}");
    let early = host
        .manage(&second.id, second.revision, Action::Start)
        .await;
    assert!(refused(early).contains("waits for"));
    assert_eq!(shop.model.requests(), Vec::<Value>::new());
    let view = board(&host).await;
    assert!(view.queued.contains(&second.id) && view.queued.len() == 1);

    let made = version(&host, &first, Action::Start).await;
    let work = checked(&host, &first, &made).await;
    assert_eq!(work.verdict.stage, Stage::ToAccept);
    rests().await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    assert_eq!(runs_of(&store, &second).await, 0);
    let work = host.work(&first.id, accept_and_merge(&work, 1)).await;
    work.unwrap();
    let next = put_up_alone(&shop, &host, &second).await;
    assert_eq!(next.base, made.commit);

    // The one start is used up. The other in the queue waits, and nobody has queued the last one.
    enqueue(&host, &third).await;
    rests().await;
    assert_eq!(board(&host).await.starts[&project].left, 0);
    let work = look(&host, &second).await;
    let begun: Vec<_> = work.automatic.begun.iter().map(|it| &it.step).collect();
    assert_eq!(begun, [&AutoStep::Run]);
    assert!(!work.automatic.queued.on);
    let all = [&first, &second, &third, &alone];
    let mut counts = vec![];
    for task in all {
        counts.push(runs_of(&store, task).await);
    }
    assert_eq!(counts, [1, 1, 0, 0]);

    // One that was cancelled after all is not what the user waited for.
    let mut fourth = task("fourth").await;
    let on = [first.id.clone()].into();
    change(&host, &mut fourth, TaskChange::Depend { on }).await;
    pause(&host, 0, true).await;
    // One more is for the third, which still waits.
    allow(&host, &project, 2).await;
    enqueue(&host, &fourth).await;
    let mut first = first;
    change(&host, &mut first, TaskChange::Cancel).await;
    // The first start by Boki has made the row of the pause.
    pause(&host, 2, false).await;
    rests().await;
    let next = look(&host, &fourth).await.automatic.next;
    assert_eq!(next, Next::NeedsYou(Some(AutoStep::Run), Need::Before));
    let early = host
        .manage(&fourth.id, fourth.revision, Action::Start)
        .await;
    assert!(refused(early).contains("waits for"));
    assert_eq!(runs_of(&store, &fourth).await, 0);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_agents_work_at_a_time_and_every_project_has_its_turn() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    pause(&host, 0, true).await;
    let mut tasks = vec![];
    for n in [0, 0, 1] {
        let (project, ..) = another(&shop, &host, n).await;
        let title = format!("queued-{}", tasks.len());
        let calls = [makes(&format!("{title}.txt"), "x")];
        let task = create(&host, &project, &title, None, &calls).await;
        enqueue(&host, &task).await;
        tasks.push(task);
        if board(&host).await.starts[&project].left == 0 {
            allow(&host, &project, 3).await;
        }
    }
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    pause(&host, 1, false).await;
    until("both agents ask", async || {
        let asks = host.snapshot().await.unwrap().pending_approvals;
        (asks.len() == 2).then_some(())
    })
    .await;
    rests().await;
    let mut counts = vec![];
    for task in &tasks {
        counts.push(runs_of(&store, task).await);
    }
    assert_eq!(counts, [1, 0, 1]);
    let next = look(&host, &tasks[1]).await.automatic.next;
    assert!(matches!(next, Next::Waits(_, Waits::Agent)), "{next:?}");

    // The place of one is enough for the next.
    let thread_of = async |task: &TaskDone| {
        let run = row_of(&store, "boki.code_run", &task.id).await?;
        Some(run["report"]["thread"].as_str()?.to_owned())
    };
    let thread = thread_of(&tasks[0]).await.unwrap();
    until("the agents of the other two ask", async || {
        let asks = host.snapshot().await.unwrap().pending_approvals;
        for ask in asks.iter().filter(|it| it.thread_id == thread) {
            let decided = host.decide_thread_approval(&thread, &ask.approval_id, true, "Approve");
            decided.await.unwrap();
        }
        let asks_in = |thread: &str| asks.iter().any(|it| it.thread_id == thread);
        let (second, third) = (thread_of(&tasks[2]).await?, thread_of(&tasks[1]).await?);
        (asks_in(&second) && asks_in(&third)).then_some(())
    })
    .await;
    assert_eq!(record(&shop, &tasks[2]).await.candidate(), None);
    for task in &tasks {
        put_up_alone(&shop, &host, task).await;
    }
    // The other project came before the second task of the first one.
    let mut begun = vec![];
    for task in &tasks {
        begun.push(look(&host, task).await.automatic.begun[0].at);
    }
    assert!(begun[0] < begun[2] && begun[2] < begun[1], "{begun:?}");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_ends_a_place_in_the_queue_needs_nobody_else() {
    let shop = Shop::new().await;
    let mut host = shop.open().await;
    let project = shop.project(&host).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    pause(&host, 0, true).await;
    allow(&host, &project, 5).await;
    let task = async |host: &PersonalHostBridge, title: &str| {
        let calls = [makes("a.txt", title)];
        let task = create(host, &project, title, Some("main"), &calls).await;
        enqueue(host, &task).await;
        task
    };
    let out = task(&host, "out").await;
    let mut edited = task(&host, "edited").await;
    let late = queue(&host, &edited).await;
    edit(&host, &mut edited, &[makes("a.txt", "other")]).await;
    let late = command(&host, "late", late).await;
    assert!(matches!(late, Err(TaskError::Stale)), "{late:?}");
    // The words that they agreed to are back, and that is not the same as agreeing again.
    edit(&host, &mut edited, &[makes("a.txt", "edited")]).await;

    // Taking one out needs neither hc nor GitHub. Putting one in does.
    let again = queue(&host, &edited).await;
    shop.code.state("offline");
    let action = TaskAction::Queue {
        task: out.id.clone(),
        revision: 0,
        on: None,
    };
    command(&host, "out-of-it", action).await.unwrap();
    let again = command(&host, "again", again).await;
    assert!(matches!(again, Err(TaskError::Dependency(_))), "{again:?}");
    shop.code.state("ok");
    pause(&host, 1, false).await;
    rests().await;
    assert_eq!(
        (runs_of(&store, &out).await, runs_of(&store, &edited).await),
        (0, 0)
    );
    assert_eq!(board(&host).await.starts[&project].left, 5);

    // One that ended without a version is not started again, not even after a restart.
    let stopped = task(&host, "stopped").await;
    until("it asks", async || {
        let asks = host.snapshot().await.unwrap().pending_approvals;
        (!asks.is_empty()).then_some(())
    })
    .await;
    let run = inspect(&host, &stopped).await;
    let stop = Action::Stop(run.generation);
    host.manage(&stopped.id, stopped.revision, stop)
        .await
        .unwrap();
    let over = until("it is over", async || {
        let run = inspect(&host, &stopped).await;
        (!run.phase.is_open()).then_some(run)
    })
    .await;
    assert_eq!(over.phase, Phase::Stopped);
    host.shutdown().await;
    drop(host);
    host = shop.open().await;
    rests().await;
    assert_eq!(runs_of(&store, &stopped).await, 1);
    assert_eq!(board(&host).await.starts[&project].left, 4);

    // Nothing more may be started, also without GitHub.
    pause(&host, 2, true).await;
    let last = task(&host, "last").await;
    shop.code.state("offline");
    let action = TaskAction::AllowStarts {
        project: project.clone(),
        revision: 0,
        allow: None,
    };
    command(&host, "no-more", action).await.unwrap();
    shop.code.state("ok");
    pause(&host, 3, false).await;
    rests().await;
    assert_eq!(runs_of(&store, &last).await, 0);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_task_starts_only_with_the_service_that_the_user_chose() {
    let shop = Shop::new().await;
    let (git, here) = (shop.root.join("bin/git"), shop.root.join("here"));
    let (hold, go) = (shop.root.join("hold"), shop.root.join("go"));
    program(
        &git,
        &format!(
            "case \"$*\" in *' worktree add '*code-*) if [ -e {} ]; then touch {}; until [ -e {} ]; do sleep 0.02; done; fi;; esac\nexec /usr/bin/git \"$@\"",
            hold.display(),
            here.display(),
            go.display()
        ),
    );
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    allow(&host, &project, 1).await;
    // The same name leads elsewhere now.
    let other = common::model::Model::default();
    let url = other.serve().await;
    host.save_provider("local", "openai-chat", &url, "test", KEY)
        .unwrap();
    let calls = [makes("a.txt", "a")];
    let task = create(&host, &project, "task", Some("main"), &calls).await;
    enqueue(&host, &task).await;
    let why = until("it could not begin", async || {
        look(&host, &task).await.automatic.failed
    })
    .await;
    assert!(why.contains("Choose it again"), "{why}");
    assert_eq!(runs_of(&store, &task).await, 0);
    assert_eq!(board(&host).await.starts[&project].left, 1);

    allow(&host, &project, 1).await;
    put_up_alone(&shop, &host, &task).await;
    assert!(shop.model.requests().is_empty() && !other.requests().is_empty());

    // The name leads elsewhere again while the copy of the task is made, after Boki has looked.
    write(&hold, "");
    let before = other.requests().len();
    let calls = [makes("b.txt", "b")];
    let task = create(&host, &project, "next", Some("main"), &calls).await;
    allow(&host, &project, 1).await;
    enqueue(&host, &task).await;
    until("the copy is made", async || here.exists().then_some(())).await;
    let url = shop.model.serve().await;
    host.save_provider("local", "openai-chat", &url, "test", KEY)
        .unwrap();
    write(&go, "");
    let over = until("it is over", async || {
        let run = inspect(&host, &task).await;
        (!run.phase.is_open()).then_some(run)
    })
    .await;
    assert_eq!(over.phase, Phase::Failed);
    assert!(shop.model.requests().is_empty() && other.requests().len() == before);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_comes_to_nothing_lets_the_next_task_start_and_is_not_repeated() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    pause(&host, 0, true).await;
    allow(&host, &project, 5).await;
    let nothing = create(&host, &project, "nothing", Some("main"), &[]).await;
    let calls = [makes("a.txt", "a")];
    // The user has one of the two places, and nobody answers what that agent asks.
    let own = create(&host, &project, "own", Some("main"), &calls).await;
    let start = host.manage(&own.id, own.revision, Action::Start);
    start.await.unwrap();
    until("it asks", async || {
        let asks = host.snapshot().await.unwrap().pending_approvals;
        (!asks.is_empty()).then_some(())
    })
    .await;
    let next = create(&host, &project, "next", Some("main"), &calls).await;
    enqueue(&host, &nothing).await;
    enqueue(&host, &next).await;
    pause(&host, 1, false).await;
    until("the next one has begun", async || {
        (runs_of(&store, &next).await == 1).then_some(())
    })
    .await;
    assert_eq!(runs_of(&store, &nothing).await, 1);
    put_up_alone(&shop, &host, &next).await;
    let failed = inspect(&host, &nothing).await;
    assert_eq!(failed.phase, Phase::Failed, "{failed:?}");
    host.shutdown().await;
    drop(host);
    let host = shop.open().await;
    rests().await;
    assert_eq!(runs_of(&store, &nothing).await, 1);
    assert_eq!(board(&host).await.starts[&project].left, 3);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_folder_ends_the_place_in_the_queue() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    pause(&host, 0, true).await;
    let calls = [makes("a.txt", "a")];
    let task = create(&host, &project, "task", None, &calls).await;
    enqueue(&host, &task).await;
    let folder = shop.root.join("moved");
    let from = shop.repo.to_str().unwrap();
    git(&shop.root, &["clone", "-q", from, folder.to_str().unwrap()]);
    shop.code.connect(&folder, "sample/shop");
    move_to(&host, &project, &folder).await;
    allow(&host, &project, 1).await;
    pause(&host, 1, false).await;
    rests().await;
    assert_eq!(runs_of(&store, &task).await, 0);
    assert!(board(&host).await.queued.is_empty());

    // The bot is set to another service. That is said before anything is used up.
    let url = shop.model.serve().await;
    host.save_provider("elsewhere", "openai-chat", &url, "test", KEY)
        .unwrap();
    host.board_action(BoardAction::Manage(Control::TaskModel {
        bot: "boki".into(),
        provider: Some("elsewhere".into()),
    }))
    .await
    .unwrap();
    enqueue(&host, &task).await;
    let why = until("it could not begin", async || {
        look(&host, &task).await.automatic.failed
    })
    .await;
    assert!(why.contains("another service"), "{why}");
    assert_eq!(runs_of(&store, &task).await, 0);
    assert_eq!(board(&host).await.starts[&project].left, 1);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_in_the_middle_of_a_start_costs_it_and_repeats_nothing() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    pause(&host, 0, true).await;
    allow(&host, &project, 3).await;
    let calls = [makes("a.txt", "a")];
    let task = create(&host, &project, "task", Some("main"), &calls).await;
    enqueue(&host, &task).await;
    host.shutdown().await;
    drop(host);
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    let go_on = json!({"format": 1, "on": false});
    put(&store, "boki.advance_pause", "all", &go_on, &[]).await;

    // The run is on record, and has no copy to work in.
    let (git, here) = (shop.root.join("bin/git"), shop.root.join("here"));
    let stops = format!(
        "case \"$*\" in *' worktree add '*code-*) touch {}; while kill -0 $PPID; do sleep 0.02; done; exit 1;; esac\nexec /usr/bin/git \"$@\"",
        here.display()
    );
    program(&git, &stops);
    shop.crash(&task, None, || here.exists()).await;
    std::fs::remove_file(git).unwrap();

    let host = shop.open().await;
    rests().await;
    assert_eq!(runs_of(&store, &task).await, 1);
    assert_eq!(board(&host).await.starts[&project].left, 2);
    assert_eq!(shop.model.requests(), Vec::<Value>::new());
    assert_eq!(look(&host, &task).await.automatic.begun.len(), 1);
    host.shutdown().await;
}

/// A task of which every run adds a line to its file, so that each has a version of its own.
async fn adds_a_line(host: &PersonalHostBridge, project: &str) -> TaskDone {
    let calls = [runs("echo line >>lines.txt")];
    create(host, project, "lines", Some("main"), &calls).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_fails_its_checks_is_put_right_twice_at_most() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    // Each version fails another one.
    let fails_at = |n: u32| {
        let line = format!("test $(wc -l <lines.txt) -ne {n}");
        check(&format!("not-{n}"), &line)
    };
    set(&host, &project, 0, [1, 2, 3].map(fails_at).into()).await;
    switch_on(&host, &project).await;
    let task = adds_a_line(&host, &project).await;
    // The user has started it, and allowed only what they queue.
    allow(&host, &project, 5).await;
    version(&host, &task, Action::Start).await;
    ends(&shop, &task, 3).await;
    rests().await;
    let next = look(&host, &task).await.automatic.next;
    let costs = Next::NeedsYou(Some(AutoStep::SendBack), Need::CostsModel);
    assert_eq!((next, runs_of(&store, &task).await), (costs, 1));

    allow_with(&host, &project, 5, true).await;
    until("the third version is checked", async || {
        approve(&host).await;
        (ended(&record(&shop, &task).await).len() == 9).then_some(())
    })
    .await;
    rests().await;
    let work = look(&host, &task).await;
    let next = Next::NeedsYou(Some(AutoStep::SendBack), Need::Fixes);
    assert_eq!(work.automatic.next, next);
    let record = &work.basis.record;
    let failed = record.fixes().map(|failed| {
        let [it] = failed else { panic!("{failed:?}") };
        let (_, evidence) = record
            .evidence()
            .find(|(id, _)| *id == it.evidence)
            .unwrap();
        let versions = record.candidates().position(|v| v.id == evidence.candidate);
        (versions.unwrap(), it.check.as_str())
    });
    assert_eq!(failed.collect::<Vec<_>>(), [(0, "not-1"), (1, "not-2")]);
    let told = prompt(&shop.model);
    assert!(
        told.contains("- not-2: test $(wc -l <lines.txt) -ne 2"),
        "{told}"
    );

    // It is for good: neither another look nor a new start of Boki brings more of them.
    host.shutdown().await;
    drop(host);
    let host = shop.open().await;
    look_anew(&host).await;
    rests().await;
    assert_eq!(runs_of(&store, &task).await, 3);
    assert_eq!(board(&host).await.starts[&project].left, 3);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repair_after_which_the_same_check_fails_is_the_last() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    set(&host, &project, 0, vec![check("never", "false")]).await;
    switch_on(&host, &project).await;
    allow_with(&host, &project, 5, true).await;
    let task = adds_a_line(&host, &project).await;
    enqueue(&host, &task).await;
    until("the second version is checked", async || {
        approve(&host).await;
        (ended(&record(&shop, &task).await).len() == 2).then_some(())
    })
    .await;
    rests().await;
    let automatic = look(&host, &task).await.automatic;
    let next = Next::NeedsYou(Some(AutoStep::SendBack), Need::NoBetter);
    assert_eq!(automatic.next, next);
    let agents = automatic.begun.iter().filter(|it| it.step.starts_agent());
    let grounds: Vec<_> = agents.map(|it| it.ground).collect();
    assert_eq!(grounds, [Ground::Queued, Ground::Failed]);
    assert_eq!(runs_of(&store, &task).await, 2);
    assert_eq!(board(&host).await.starts[&project].left, 3);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_that_is_not_in_the_folder_stays_and_costs_nothing() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    set(&host, &project, 0, vec![check("never", "false")]).await;
    let task = adds_a_line(&host, &project).await;
    let version = version(&host, &task, Action::Start).await;
    checked(&host, &task, &version).await;
    let folder = shop.root.join("moved");
    let from = shop.repo.to_str().unwrap();
    // Otherwise Git takes over all objects, whether a branch leads to them or not.
    let clone = ["clone", "-q", "--no-local", from, folder.to_str().unwrap()];
    git(&shop.root, &clone);
    shop.code.connect(&folder, "sample/shop");
    move_to(&host, &project, &folder).await;
    switch_on(&host, &project).await;
    allow_with(&host, &project, 1, true).await;
    let why = until("it could not begin", async || {
        look(&host, &task).await.automatic.failed
    })
    .await;
    assert!(why.contains("not in the project folder"), "{why}");
    assert_eq!(record(&shop, &task).await.candidate(), Some(&version));
    assert_eq!(runs_of(&store, &task).await, 1);
    assert_eq!(board(&host).await.starts[&project].left, 1);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repair_does_not_begin_where_the_version_did_not() {
    let shop = Shop::new().await;
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    set(&host, &project, 0, vec![check("never", "false")]).await;
    let task = adds_a_line(&host, &project).await;
    let version = version(&host, &task, Action::Start).await;
    checked(&host, &task, &version).await;
    // The user has taken it over by hand, so the branch is at the version itself.
    git(&shop.repo, &["merge", "-q", "--ff-only", &version.commit]);
    switch_on(&host, &project).await;
    allow_with(&host, &project, 1, true).await;
    let why = until("it could not begin", async || {
        look(&host, &task).await.automatic.failed
    })
    .await;
    assert!(why.contains("branch has moved"), "{why}");
    assert_eq!(record(&shop, &task).await.candidate(), Some(&version));
    assert_eq!(runs_of(&store, &task).await, 1);
    assert_eq!(board(&host).await.starts[&project].left, 1);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn taking_the_starts_back_calls_off_a_repair_at_every_moment() {
    let shop = Shop::new().await;
    stands_still(&shop);
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    set(&host, &project, 0, vec![check("never", "false")]).await;
    let task = adds_a_line(&host, &project).await;
    let version = version(&host, &task, Action::Start).await;
    checked(&host, &task, &version).await;
    pause(&host, 0, true).await;
    switch_on(&host, &project).await;
    let held = shop.root.join("held");
    let begun = look(&host, &task).await.automatic.begun;
    let asked = shop.model.requests().len();
    let mut moments = 0;
    for at in 1.. {
        allow_with(&host, &project, 5, true).await;
        stand_still_at(&shop, at);
        pause(&host, 2 * at as u64 - 1, false).await;
        let is_held = until("it stands still or is past it", async || {
            let is_over = runs_of(&store, &task).await > 1;
            (held.exists() || is_over).then_some(!is_over)
        })
        .await;
        if !is_held {
            write(&shop.root.join("go"), "");
            break;
        }
        let action = TaskAction::AllowStarts {
            project: project.clone(),
            revision: 0,
            allow: None,
        };
        command(&host, &format!("off-{at}"), action).await.unwrap();
        write(&shop.root.join("go"), "");
        tokio::time::sleep(Duration::from_millis(700)).await;
        // It is still the version to judge: one that is sent back has somebody who works on it.
        let now = record(&shop, &task).await;
        assert_eq!(now.candidate(), Some(&version), "at call {at} of Git");
        assert_eq!(runs_of(&store, &task).await, 1);
        assert_eq!(look(&host, &task).await.automatic.begun, begun);
        assert_eq!(shop.model.requests().len(), asked);
        pause(&host, 2 * at as u64, true).await;
        std::fs::remove_file(shop.root.join("at")).unwrap();
        moments += 1;
    }
    assert!(moments > 1, "{moments}");
    host.shutdown().await;
}

/// The user calls the start off while Boki is about to make it, at every call of Git and GitHub on
/// the way.
async fn is_called_off_at_every_moment(what: &str) {
    let shop = Shop::new().await;
    stands_still(&shop);
    let host = shop.open().await;
    let project = shop.project(&host).await;
    let store = SqliteStore::open(&shop.root.join("state/host/byok.sqlite")).unwrap();
    let calls = [makes("a.txt", "a")];
    let task = create(&host, &project, "task", Some("main"), &calls).await;
    let held = shop.root.join("held");
    let (mut paused, mut moments) = (0, 0);
    for at in 1.. {
        pause(&host, paused, true).await;
        allow(&host, &project, 5).await;
        enqueue(&host, &task).await;
        stand_still_at(&shop, at);
        pause(&host, paused + 1, false).await;
        paused += 2;
        let is_held = until("it stands still or is past it", async || {
            let is_over = runs_of(&store, &task).await > 0;
            (held.exists() || is_over).then_some(!is_over)
        })
        .await;
        if !is_held {
            write(&shop.root.join("go"), "");
            break;
        }
        match what {
            "pause" => {
                pause(&host, paused, true).await;
                paused += 1;
            }
            "allowance" => {
                let action = TaskAction::AllowStarts {
                    project: project.clone(),
                    revision: 0,
                    allow: None,
                };
                let request = format!("off-{at}");
                command(&host, &request, action).await.unwrap();
            }
            _ => {
                let action = TaskAction::Queue {
                    task: task.id.clone(),
                    revision: 0,
                    on: None,
                };
                let request = format!("off-{at}");
                command(&host, &request, action).await.unwrap();
            }
        }
        write(&shop.root.join("go"), "");
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(
            runs_of(&store, &task).await,
            0,
            "{what} at call {at} of Git"
        );
        assert_eq!(shop.model.requests(), Vec::<Value>::new());
        let left = if what == "allowance" { 0 } else { 5 };
        assert_eq!(board(&host).await.starts[&project].left, left);
        assert_eq!(look(&host, &task).await.automatic.begun, []);
        std::fs::remove_file(shop.root.join("at")).unwrap();
        moments += 1;
    }
    assert!(moments > 1, "{what}: {moments}");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_calls_off_a_start_at_every_moment() {
    is_called_off_at_every_moment("pause").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn taking_the_starts_back_calls_off_a_start_at_every_moment() {
    is_called_off_at_every_moment("allowance").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn taking_a_task_out_of_the_queue_calls_off_its_start_at_every_moment() {
    is_called_off_at_every_moment("queue").await;
}
