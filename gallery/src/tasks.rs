//! Made-up tasks in every state that their page can show. The verdicts are the real ones.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use boki_app::managed::{
    Action, Checking, OnNewBase, Phase, REVIEWER, Report, Reviewing, UnkeptReview, Work, WorkAction,
};
use boki_app::store::StoreBackend;
use boki_app::tasks::{
    Agent, Answer, Basis, Brief, By, Candidate, Carried, Check, Entry, Evidence, Fact, Finding,
    GitHubBinding, Opinion, Origin, Outcome, Project, Record, Repository, Reviews, Round, Rules,
    Seat, Sender, Stage, StoredRules, Task, TaskQuery, TaskState, TaskTotals, TaskView, decide,
};
use serde_json::{from_value, json};

use crate::delivery;

const MINUTE: u64 = 60_000;
const BASE: &str = "3f1c9a7e52d04b8896aa1c5f0e7d2b4c6a8f9013";
/// Twenty times: where the branch is now.
const MOVED: &str = "9d";

/// The time at the start. The page looks again every other second and draws only what is new.
fn now() -> u64 {
    static START: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *START.get_or_init(|| {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        since.expect("after 1970").as_millis() as u64
    })
}

fn project() -> Project {
    Project {
        id: "shop".into(),
        root: "/work/shop".into(),
        common_dir: "/work/shop/.git".into(),
        core_id: Some("sample".into()),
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

/// Of the tasks whose reviewers are at work, more are wanted.
fn rules(id: &str) -> Rules {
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
            count: match id {
                "reading" => 3,
                "blocks" | "last" => 2,
                _ => 1,
            },
            other_model: id == "other",
        }),
        carry_reviews: true,
        valid_ms: None,
        revision: 1,
    }
}

const TASKS: [(&str, &str, Option<Phase>); 31] = [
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
    (
        "moved-read",
        "Show the opening hours of each shop",
        Some(Phase::Ended),
    ),
    (
        "conflict",
        "搜索结果按库存排序，缺货的排在最后并标明到货时间",
        Some(Phase::Ended),
    ),
    ("cant", "Split the long address line", Some(Phase::Ended)),
    ("there", "Spell the names of the towns", Some(Phase::Ended)),
    ("rebased", "Warn before a price is zero", Some(Phase::Ended)),
    ("back", "Remember the last address", Some(Phase::Ended)),
    ("reviews", "Name the shop in every mail", Some(Phase::Ended)),
    (
        "reading",
        "Send one mail for each order",
        Some(Phase::Ended),
    ),
    (
        "blocks",
        "退款金额按原汇率计算，并写进对账单",
        Some(Phase::Ended),
    ),
    ("last", "Keep the cart for a week", Some(Phase::Ended)),
    ("other", "Send the invoice as a PDF", Some(Phase::Ended)),
    (
        "unkept",
        "Print the address in capitals",
        Some(Phase::Ended),
    ),
    ("rules", "Write the change log", Some(Phase::Ended)),
    (
        "accept",
        "Show the parcel weight in the cart",
        Some(Phase::Ended),
    ),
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
        origin: Origin::Run,
    }
}

fn result(n: usize, check: usize, outcome: Outcome, limits: &str) -> Entry {
    let check = &rules("").checks[check];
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

fn finding(problem: &str, evidence: &str, advice: &str) -> Finding {
    Finding {
        problem: problem.into(),
        evidence: evidence.into(),
        advice: advice.into(),
    }
}

/// The whole answer of a reviewer.
fn said(opinion: &Opinion) -> String {
    let (verdict, findings) = match opinion {
        Opinion::Passes { remarks } => ("pass", remarks),
        Opinion::Blocks { findings } => ("block", findings),
        Opinion::Ended => return "It looks good to me.".into(),
    };
    let findings: Vec<_> = findings
        .iter()
        .map(|it| {
            format!(
                r#"{{"blocking": {}, "problem": {:?}, "evidence": {:?}, "advice": {:?}}}"#,
                verdict == "block",
                it.problem,
                it.evidence,
                it.advice
            )
        })
        .collect();
    format!(
        r#"{{"verdict": "{verdict}", "findings": [{}]}}"#,
        findings.join(", ")
    )
}

/// Reviewers who are asked about a version together, and what those have said who are done.
fn round(id: &str, n: usize, since: Option<usize>, answers: Vec<Option<Opinion>>) -> Vec<Entry> {
    let project = project();
    let task = task(TASKS.iter().position(|it| it.0 == id).expect("a task"));
    let basis = Basis {
        task,
        project,
        rules: rules_of(id),
        record: Record::default(),
    };
    let facts = basis.facts(None, now()).expect("facts");
    let seat = |at: usize| format!("review-{n}-{at}");
    let seats = (0..answers.len()).map(|at| Seat {
        id: seat(at),
        reviewer: format!("{REVIEWER}{}", at + 1),
        model: None,
        input: "f".repeat(64),
    });
    let policy = facts.policy.clone().expect("rules");
    let mut all = vec![Entry::Asked(Round {
        candidate: format!("version-{n}"),
        since: since.map(|n| format!("version-{n}")),
        policy: policy.fingerprint(),
        brief: facts.brief(),
        count: answers.len() as u8,
        other_model: false,
        seats: seats.collect(),
    })];
    let covers = match since {
        None => {
            "The goal, the conditions, the project rules, the check results and all changes of this version, as text."
        }
        Some(_) => {
            "What changed since version 1b7e2d9, what that touches, and the earlier findings. All changes were there to read."
        }
    };
    let no_tools = "The reviewer had no tools. Files that didn’t change and the output of the checks were not given.";
    for (at, opinion) in answers.into_iter().enumerate() {
        let Some(opinion) = opinion else { continue };
        let ended = opinion == Opinion::Ended;
        let limits = match ended {
            true => format!(
                "{no_tools}\nThe answer was not in the form that Boki asked for, so it counts for nothing."
            ),
            false => format!("{no_tools}\nOnly named, because it isn’t text: assets/stamp.png"),
        };
        all.push(Entry::Evidence(Evidence {
            candidate: format!("version-{n}"),
            fact: Fact::Review {
                review: seat(at),
                opinion,
            },
            by: match ended {
                true => By::Boki,
                false => By::Agent(Agent {
                    id: format!("{REVIEWER}{}", at + 1),
                    run: seat(at),
                    model: None,
                }),
            },
            covers: covers.into(),
            limits,
            at: now() - 4 * MINUTE,
            artifact: "/Users/sample/Library/Application Support/Boki/review-answer/a.txt".into(),
        }));
    }
    all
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
        by: Sender::User {
            reason: reason.into(),
        },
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
        "moved-read" | "rebased" => {
            let passes = Opinion::Passes { remarks: vec![] };
            let mut all = vec![made(1), passed(1, 0), passed(1, 1), passed(1, 2)];
            all.extend(round(id, 1, None, vec![Some(passes)]));
            if id == "rebased" {
                let limits = "Ignored by Git and not in it: target/, .env";
                all.push(Entry::Candidate(Candidate {
                    base: MOVED.repeat(20),
                    implementers: vec![By::Boki],
                    origin: Origin::Rebase {
                        of: "version-1".into(),
                        carried: Some(Carried {
                            patch: "f".repeat(64),
                            // The answer of the round is the last entry.
                            reviews: vec![format!("{id}-{}", all.len() - 1)],
                        }),
                    },
                    ..version(2, target, limits)
                }));
                all.push(passed(2, 0));
            }
            all
        }
        "moved" | "conflict" | "cant" | "there" | "reviews" | "other" => {
            vec![made(1), passed(1, 0), passed(1, 1), passed(1, 2)]
        }
        "reading" => {
            let remark = finding(
                "The subject repeats the name of the shop.",
                "src/mail.rs:41 `format!(\"{shop} - {shop} order\")`",
                "Name it once.",
            );
            let first = Opinion::Passes {
                remarks: vec![remark],
            };
            let mut all = vec![made(1), passed(1, 0), passed(1, 1), passed(1, 2)];
            all.extend(round(id, 1, None, vec![Some(first), None, None]));
            all
        }
        "unkept" => {
            let mut all = vec![made(1), passed(1, 0), passed(1, 1), passed(1, 2)];
            all.extend(round(id, 1, None, vec![None]));
            all
        }
        "blocks" => {
            let findings = vec![
                finding(
                    "部分退款仍然使用当天的汇率。订单创建后汇率有变化时，退款金额会和付款金额对不上，对账单里会出现无法解释的差额。",
                    "src/refund.rs:88 `let rate = rates.today(order.currency)`",
                    "改用订单上保存的汇率，并加一个汇率变化后部分退款的测试。",
                ),
                finding(
                    "对账单没有写明使用了哪个汇率。",
                    "src/statement.rs:27",
                    "在退款一行加上汇率和它的日期。",
                ),
            ];
            let mut all = vec![made(1), passed(1, 0), passed(1, 1), passed(1, 2)];
            let answers = vec![Some(Opinion::Blocks { findings }), Some(Opinion::Ended)];
            all.extend(round(id, 1, None, answers));
            all
        }
        "last" => {
            let blocks = |problem: &str| Opinion::Blocks {
                findings: vec![finding(
                    problem,
                    "src/cart.rs:112",
                    "Compare the times in UTC.",
                )],
            };
            let passes = Opinion::Passes { remarks: vec![] };
            let mut all = vec![made(1), passed(1, 0), passed(1, 1), passed(1, 2)];
            let first = vec![
                Some(blocks("The cart is emptied an hour early in summer.")),
                Some(passes.clone()),
            ];
            all.extend(round(id, 1, None, first));
            all.extend([
                back("- The cart is emptied an hour early in summer."),
                made(2),
                passed(2, 0),
                passed(2, 1),
                passed(2, 2),
            ]);
            let second = vec![
                Some(passes),
                Some(blocks("Now it is emptied an hour late in winter.")),
            ];
            all.extend(round(id, 2, Some(1), second));
            all
        }
        "rules" => vec![made(1)],
        id if delivery::HANDED.contains(&id) => {
            let mut all = vec![made(1), passed(1, 0), passed(1, 1), passed(1, 2)];
            let passes = Opinion::Passes { remarks: vec![] };
            if id == "accept" {
                let findings = vec![finding(
                    "A cart without a parcel shows 0 kg.",
                    "src/cart.rs:64 `format!(\"{weight} kg\")`",
                    "Leave the line out.",
                )];
                let blocks = Opinion::Blocks { findings };
                all.extend(round(id, 1, None, vec![Some(blocks)]));
                all.extend([back(""), made(2), passed(2, 0), passed(2, 1), passed(2, 2)]);
                all.extend(round(id, 2, Some(1), vec![Some(passes)]));
            } else if delivery::REVIEWED.contains(&id) {
                all.extend(round(id, 1, None, vec![Some(passes)]));
            }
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

fn rules_of(id: &str) -> StoredRules {
    match id {
        "rules" => StoredRules::None,
        id if delivery::HANDED.contains(&id) => StoredRules::Rules(delivery::rules(id, rules(id))),
        _ => StoredRules::Rules(rules(id)),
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
    let tip = match id {
        "moved" | "moved-read" | "conflict" | "cant" | "there" | "rebased" => MOVED.repeat(20),
        _ => BASE.into(),
    };
    let on_new_base = match id {
        "moved" => Some(OnNewBase::Fits {
            same: false,
            reviews: 0,
        }),
        "moved-read" => Some(OnNewBase::Fits {
            same: true,
            reviews: 1,
        }),
        "conflict" => Some(OnNewBase::Conflict {
            files: [
                "src/search/results.rs",
                "src/search/stock_order.rs",
                "locales/zh-Hans/search.json",
                "assets/icons/out-of-stock.svg",
            ]
            .map(Into::into)
            .into(),
            file_count: 7,
            program: true,
        }),
        "there" => Some(OnNewBase::There),
        "cant" => Some(OnNewBase::Cant(
            "Boki needs Git 2.41 or newer to put this change on the new base.".into(),
        )),
        _ => None,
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
    let unkept_reviews = match id {
        "unkept" => vec![UnkeptReview {
            seat: "review-1-0".into(),
            why: "This was saved by a newer Boki. Update Boki to change it.".into(),
        }],
        _ => vec![],
    };
    let reviewing = (id == "reading").then(|| Reviewing {
        candidate: "version-1".into(),
        reading: [("review-1-1".into(), now() - MINUTE)].into(),
    });
    Work {
        basis,
        verdict,
        checking,
        seats_held: match &reviewing {
            Some(_) => (0..3).map(|at| format!("review-1-{at}")).collect(),
            None => vec![],
        },
        reviewing,
        unkept: None,
        unkept_reviews,
        handover,
        on_new_base,
        rebased: (id == "rebased").then(|| {
            " src/price.rs | 3 +++\n\n@@ -40,2 +40,5 @@\n+    if price.is_zero() {\n+        warn(price);\n+    }".into()
        }),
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
                working: 10,
                review: 11,
                done: 2,
                ..TaskTotals::default()
            },
            newer_projects: vec![],
            newer_tasks: vec![],
            other_runs: vec![],
        }));
    }

    fn manage(&self, id: String, _: u64, _: Action, answer: Answer<Option<Report>>) {
        let at = TASKS.iter().position(|it| it.0 == id).expect("a task");
        let _ = answer.send(Ok(report(at)));
    }

    fn work(&self, id: String, _: WorkAction, answer: Answer<Work>) {
        let _ = answer.send(Ok(work(&id)));
    }

    fn check_output(&self, task: String, evidence: String, answer: Answer<String>) {
        let record = work(&task).basis.record;
        let found = record.evidence().find(|(id, _)| *id == evidence);
        if let Some(Fact::Review { opinion, .. }) = found.map(|(_, it)| &it.fact) {
            let _ = answer.send(Ok(said(opinion)));
            return;
        }
        if evidence.starts_with("review-") {
            let _ = answer.send(Ok(said(&Opinion::Passes { remarks: vec![] })));
            return;
        }
        let lines = "[…]\nerror: this expression creates a reference which is immediately dereferenced\n  --> src/total.rs:14:22\nerror: could not compile `shop` (lib) due to 1 previous error";
        let _ = answer.send(Ok(lines.into()));
    }

    fn project_rules(&self, _: String, answer: Answer<StoredRules>) {
        let _ = answer.send(Ok(StoredRules::Rules(rules(""))));
    }
}
