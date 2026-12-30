//! Made-up tasks in every state that their page can show. The verdicts are the real ones.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use boki_app::managed::{Action, Checking, Phase, Report, Work, WorkAction};
use boki_app::store::StoreBackend;
use boki_app::tasks::{
    Agent, Answer, Basis, Brief, By, Candidate, Check, Entry, Evidence, Fact, GitHubBinding,
    Outcome, Project, Record, Repository, Reviews, Rules, Stage, Task, TaskQuery, TaskState,
    TaskTotals, TaskView, decide,
};
use serde_json::{from_value, json};

use crate::delivery;

const MINUTE: u64 = 60_000;
const BASE: &str = "3f1c9a7e52d04b8896aa1c5f0e7d2b4c6a8f9013";

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.expect("after 1970").as_millis() as u64
}

fn project() -> Project {
    Project {
        id: "shop".into(),
        root: "/work/shop".into(),
        common_dir: "/work/shop/.git".into(),
        binding: Some(GitHubBinding {
            host: "github.com".into(),
            account_id: 1,
            repository_id: 12,
            full_name: "sample/shop".into(),
            remote: "origin".into(),
            base_sha: BASE.into(),
        }),
        target: Some("main".into()),
        created_at: 1,
        revision: 1,
    }
}

fn rules() -> Rules {
    let check = |name: &str, command: &str, minutes: u64| Check {
        name: name.into(),
        command: command.into(),
        limit_s: minutes * 60,
    };
    Rules {
        checks: vec![
            check("Tests", "cargo test --locked", 20),
            check("Style", "cargo fmt --check && cargo clippy", 10),
            check("Prices", "scripts/check-prices.sh", 5),
        ],
        reviews: Some(Reviews::Needed {
            count: 1,
            other_model: false,
        }),
        valid_ms: None,
        revision: 1,
    }
}

const TASKS: [(&str, &str, Option<Phase>); 21] = [
    ("new", "Show prices with tax", None),
    (
        "running",
        "Export the orders of a month",
        Some(Phase::Running),
    ),
    ("held", "Compress the product pictures", Some(Phase::Held)),
    (
        "checking",
        "Round totals the same way everywhere",
        Some(Phase::Ended),
    ),
    (
        "failed",
        "结账页面支持多种货币，并在汇率过期时提示用户重新确认",
        Some(Phase::Ended),
    ),
    (
        "moved",
        "Sort the search results by stock",
        Some(Phase::Ended),
    ),
    ("back", "Remember the last address", Some(Phase::Ended)),
    ("reviews", "Name the shop in every mail", Some(Phase::Ended)),
    ("rules", "Write the change log", Some(Phase::Ended)),
    ("accept", "Keep the cart for a week", Some(Phase::Ended)),
    ("dirty", "Print the invoice on one page", Some(Phase::Ended)),
    ("waits", "Read prices from the new list", Some(Phase::Ended)),
    (
        "merge",
        "Ask before an order is deleted",
        Some(Phase::Ended),
    ),
    ("has-it", "Fix the link in the footer", Some(Phase::Ended)),
    ("lapsed", "Count returns in the report", Some(Phase::Ended)),
    (
        "merging",
        "Show the stock beside the price",
        Some(Phase::Ended),
    ),
    (
        "broke-off",
        "把发票编号改成按年份重新计数，并保留旧编号",
        Some(Phase::Ended),
    ),
    ("unknown", "Sort the orders by date", Some(Phase::Ended)),
    ("merged", "Say when a parcel is late", Some(Phase::Ended)),
    (
        "behind",
        "Shorten the mail about returns",
        Some(Phase::Ended),
    ),
    (
        "own-filter",
        "Replace the picture of the shop",
        Some(Phase::Ended),
    ),
];

fn task(at: usize) -> Task {
    let (id, title, _) = TASKS[at];
    Task {
        id: id.into(),
        project: "shop".into(),
        brief: Brief {
            title: title.into(),
            goal: "The cart, the invoice and the export show the same total to the cent.".into(),
            criteria: vec!["The totals of last month don’t change".into()],
            delivery: Some(
                if id == "lapsed" {
                    delivery::LONG
                } else {
                    "main"
                }
                .into(),
            ),
        },
        source: None,
        parent: None,
        dependencies: Default::default(),
        order: at as u64,
        state: TaskState::Todo,
        pause_reason: String::new(),
        created_at: 1,
        updated_at: 1,
        revision: 1,
    }
}

fn version(n: usize, target: &str, limits: &str) -> Candidate {
    Candidate {
        id: format!("version-{n}"),
        repository: Repository {
            host: "github.com".into(),
            id: 12,
        },
        base: BASE.into(),
        commit: format!("{n}b7e2d91c4f05a63d8e1f2a7b9c0d4e5f6a78123"),
        target: Some(target.into()),
        implementers: vec![By::Agent(Agent {
            id: "boki".into(),
            run: "attempt-1".into(),
            model: None,
        })],
        limits: limits.into(),
    }
}

fn result(n: usize, check: usize, outcome: Outcome, limits: &str) -> Entry {
    let check = &rules().checks[check];
    Entry::Evidence(Evidence {
        candidate: format!("version-{n}"),
        fact: Fact::Check {
            check: check.name.clone(),
            definition: check.definition(),
            outcome,
        },
        by: By::Boki,
        covers: check.command.clone(),
        limits: limits.into(),
        at: now() - 9 * MINUTE,
        artifact: "/Users/sample/Library/Application Support/Boki/check-output/a.log".into(),
    })
}

fn entries(id: &str) -> Vec<Entry> {
    let target = task_of(id).brief.delivery.unwrap_or_default();
    let target = &*target;
    let made = |n| {
        Entry::Candidate(version(
            n,
            target,
            "Ignored by Git and not in it: target/, .env",
        ))
    };
    let passed = |n, check| result(n, check, Outcome::Passed, "");
    let back = |reason: &str| Entry::SentBack {
        candidate: "version-1".into(),
        reason: reason.into(),
        by: By::User,
    };
    match id {
        "checking" => vec![
            made(1),
            passed(1, 0),
            back("The export still rounds down."),
            made(2),
            passed(2, 0),
        ],
        "failed" => vec![
            made(1),
            passed(1, 0),
            result(
                1,
                1,
                Outcome::Failed,
                "It changed files in its copy. This version doesn’t have those changes.",
            ),
            result(
                1,
                2,
                Outcome::Unfinished,
                "It took longer than its time limit.",
            ),
        ],
        "back" => vec![made(1), passed(1, 0), back("Ask before it is stored.")],
        "moved" | "reviews" => vec![made(1), passed(1, 0), passed(1, 1), passed(1, 2)],
        "rules" => vec![made(1)],
        id if delivery::HANDED.contains(&id) => {
            let mut all = vec![made(1), passed(1, 0), passed(1, 1), passed(1, 2)];
            let basis = Basis {
                task: task_of(id),
                project: project(),
                rules: rules_of(id),
                record: Record::default(),
            };
            all.extend(delivery::accepted(
                id,
                &basis.facts(None, 1).expect("facts"),
            ));
            all
        }
        _ => vec![],
    }
}

fn task_of(id: &str) -> Task {
    task(TASKS.iter().position(|it| it.0 == id).expect("a task"))
}

fn rules_of(id: &str) -> Option<Rules> {
    match id {
        "rules" => None,
        id if delivery::HANDED.contains(&id) => Some(delivery::rules(rules())),
        _ => Some(rules()),
    }
}

fn work(id: &str) -> Work {
    let handed = delivery::HANDED.contains(&id);
    let mut record = Record::default();
    record.entries = entries(id)
        .into_iter()
        .enumerate()
        .map(|(n, entry)| {
            let filed = json!({
                "request": format!("{id}-{n}"), "input": "", "at": now() - 9 * MINUTE,
                "entry": entry,
            });
            from_value(filed).expect("an entry")
        })
        .collect();
    let basis = Basis {
        task: task_of(id),
        project: project(),
        rules: rules_of(id),
        record,
    };
    let tip = if id == "moved" {
        "9d".repeat(20)
    } else {
        BASE.into()
    };
    let mut facts = basis.facts(Some(tip), now()).expect("facts");
    facts.delivered = delivery::delivered(id);
    let verdict = decide(&basis.record, &facts);
    let handover = handed.then(|| delivery::handover(id, &task_of("unknown"), now()));
    let checking = (id == "checking").then(|| Checking {
        candidate: "version-2".into(),
        check: "Style".into(),
        since: now() - 2 * MINUTE,
    });
    Work {
        basis,
        verdict,
        checking,
        handover,
    }
}

fn report(at: usize) -> Option<Report> {
    let phase = TASKS[at].2?;
    let summary = match phase {
        Phase::Held => "A changed file needs a filter such as Git LFS, which Boki doesn’t run.",
        _ => "",
    };
    let diff = match phase {
        Phase::Ended => {
            " src/total.rs | 4 ++--\n\n@@ -12,4 +12,4 @@\n-    (net * rate).floor()\n+    round_half_up(net * rate)"
        }
        _ => "",
    };
    Some(Report {
        generation: 1,
        phase,
        summary: summary.into(),
        checkout: "/Users/sample/Library/Application Support/Boki/worktrees/code-17".into(),
        base: BASE.into(),
        diff: diff.into(),
        terminal: Some("t4".into()),
        thread: String::new(),
    })
}

pub struct Tasks;

impl StoreBackend for Tasks {
    fn tasks(&self, _: TaskQuery, answer: Answer<TaskView>) {
        let phases = TASKS.iter().filter_map(|it| Some((it.0.into(), it.2?)));
        let stages = TASKS.iter().filter(|it| !entries(it.0).is_empty());
        let stages: BTreeMap<String, Stage> = stages
            .map(|it| (it.0.into(), work(it.0).verdict.stage))
            .collect();
        let _ = answer.send(Ok(TaskView {
            projects: vec![project()],
            tasks: (0..TASKS.len()).map(task).collect(),
            phases: phases.collect(),
            stages,
            active: None,
            next: None,
            totals: TaskTotals {
                todo: 3,
                working: 6,
                review: 10,
                done: 2,
                ..TaskTotals::default()
            },
            newer_projects: vec![],
            newer_tasks: vec![],
        }));
    }

    fn manage(&self, id: String, _: u64, _: Action, answer: Answer<Option<Report>>) {
        let at = TASKS.iter().position(|it| it.0 == id).expect("a task");
        let _ = answer.send(Ok(report(at)));
    }

    fn work(&self, id: String, _: WorkAction, answer: Answer<Work>) {
        let _ = answer.send(Ok(work(&id)));
    }

    fn check_output(&self, _: String, _: String, answer: Answer<String>) {
        let lines = "[…]\nerror: this expression creates a reference which is immediately dereferenced\n  --> src/total.rs:14:22\nerror: could not compile `shop` (lib) due to 1 previous error";
        let _ = answer.send(Ok(lines.into()));
    }

    fn project_rules(&self, _: String, answer: Answer<Option<Rules>>) {
        let _ = answer.send(Ok(Some(rules())));
    }
}
